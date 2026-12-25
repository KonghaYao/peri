//! 快照提交协调器：集中执行身份失效门并发布类型明确的部分更新。
//!
//! 这个协调器负责两项不变量：一次发布先重验整批观察身份，任何会话或列表视图
//! 变化都拒绝整批结果；通过后只在一个短写锁中修改各补丁声明的
//! `SERVICE_SNAPSHOT` 字段，禁止 clone 后整体替换。各字段仍用 `PartialEq` 短路，
//! 相同值不会产生 atom 更新通知。

use crate::acp_client::AcpTuiClient;

/// 一批查询开始时捕获的会话与列表视图身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProjectionIdentity {
    pub(super) active_cwd: Option<String>,
    pub(super) session_id: String,
    pub(super) session_generation: Option<(String, u64)>,
    pub(super) scope: ThreadBrowserScope,
    pub(super) archived: bool,
    pub(super) page_count: u32,
    /// 前端重置代次。会话边界的清场与回退分支把会话号置空（`None` 目标），此时
    /// `session_id` 前后同为空串、`session_generation` 前后同为 `None`——单看上面六项
    /// 分不出批次落在边界哪一侧。`BRIDGE_RESET_COUNTER` 是边界自己的代次，纳入后跨
    /// 边界的批次一律整批放弃；列表面板的回写身份也用同一代次。
    pub(super) bridge_reset: u64,
    pub(super) mcp_revision: u64,
    /// 本批 Cron 查询领取的起始序号：查询开始（周期与重读）时领取，发布时要求它
    /// **大于**最后已发布序号。它表达「这次查询比哪些查询更晚发起」，与响应到达
    /// 顺序无关：早发起的结果无论先到后到都被晚发起的结果淘汰，晚发起的结果即使
    /// 先到也照常发布。
    pub(super) cron_query_seq: u64,
}

/// 进程采样字段，只能更新 `memory_mb` 与 `cpu_percent`。
#[derive(Clone, Copy, Debug)]
pub(super) struct ProcessSnapshotPatch {
    pub(super) memory_mb: u64,
    pub(super) cpu_percent: f32,
}

/// 会话运行字段，只能更新 provider/model/effort/permission。
#[derive(Clone, Debug)]
pub(super) struct SessionSnapshotPatch {
    pub(super) provider_name: String,
    pub(super) model_alias: String,
    pub(super) model_name: String,
    pub(super) effort: String,
    pub(super) permission_mode: String,
}

/// 会话服务统计字段，只能更新 MCP 与 Cron 汇总。
#[derive(Clone, Debug)]
pub(super) struct ServiceSnapshotPatch {
    pub(super) mcp: McpStatusSnapshot,
    pub(super) cron_total: usize,
    pub(super) cron_enabled: usize,
}

/// 统一入口接受的部分更新。各变体的字段边界就是对应协调器的写权限。
#[derive(Clone, Debug)]
pub(super) enum SnapshotPatch {
    Cwd(String),
    Process(ProcessSnapshotPatch),
    Session(SessionSnapshotPatch),
    Services(ServiceSnapshotPatch),
    Mcp(McpStatusSnapshot),
}

/// 会话运行字段的**部分**更新：`None` 表示本次不改该字段。
///
/// 这是面板侧「已落盘的运行态变更」用的窄入口：只改自己确实改动的字段，不必
/// clone 整份快照再回写（方案 §7.2）。`permission_mode` 不在写权限内——权限模式
/// 由会话投影按观察值发布，面板不直接改。
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionFieldUpdate {
    pub(crate) provider_name: Option<String>,
    pub(crate) model_alias: Option<String>,
    pub(crate) model_name: Option<String>,
    pub(crate) effort: Option<String>,
}

impl SessionFieldUpdate {
    /// 是否有字段需要改写；无改动时连写句柄都不获取。
    fn changes(&self, snapshot: &ServiceSnapshot) -> bool {
        self.provider_name
            .as_ref()
            .is_some_and(|value| snapshot.provider_name != *value)
            || self
                .model_alias
                .as_ref()
                .is_some_and(|value| snapshot.model_alias != *value)
            || self
                .model_name
                .as_ref()
                .is_some_and(|value| snapshot.model_name != *value)
            || self
                .effort
                .as_ref()
                .is_some_and(|value| snapshot.effort != *value)
    }
}

/// 只修改会话运行字段的部分发布入口。
///
/// 与 [`commit_projection`] 共用同一写点与字段边界：在单个短写锁内逐字段比较后
/// 落值，相同值不产生 atom 更新通知。二者差别只在来源——`commit_projection` 提交
/// 一轮查询观察到的完整运行态（需要身份失效门），本函数提交已确认的运行态变更。
pub(crate) fn publish_session_fields(update: SessionFieldUpdate) -> bool {
    let handle = SERVICE_SNAPSHOT.state();
    let changed = {
        let snapshot = handle.read();
        update.changes(&snapshot)
    };
    if !changed {
        return false;
    }
    let mut snapshot = handle.write();
    apply_session_fields(&mut snapshot, &update);
    true
}

/// 逐字段比较后落值：只改 `Some` 的字段，`None` 保持快照现值。
fn apply_session_fields(snapshot: &mut ServiceSnapshot, update: &SessionFieldUpdate) {
    if let Some(provider_name) = &update.provider_name
        && snapshot.provider_name != *provider_name
    {
        snapshot.provider_name = provider_name.clone();
    }
    if let Some(model_alias) = &update.model_alias
        && snapshot.model_alias != *model_alias
    {
        snapshot.model_alias = model_alias.clone();
    }
    if let Some(model_name) = &update.model_name
        && snapshot.model_name != *model_name
    {
        snapshot.model_name = model_name.clone();
    }
    if let Some(effort) = &update.effort
        && snapshot.effort != *effort
    {
        snapshot.effort = effort.clone();
    }
}

impl SnapshotPatch {
    #[must_use]
    fn matches(&self, snapshot: &ServiceSnapshot) -> bool {
        match self {
            Self::Cwd(cwd) => snapshot.cwd == *cwd,
            Self::Process(process) => {
                snapshot.memory_mb == process.memory_mb
                    && snapshot.cpu_percent == process.cpu_percent.round()
            }
            Self::Session(session) => {
                snapshot.provider_name == session.provider_name
                    && snapshot.model_alias == session.model_alias
                    && snapshot.model_name == session.model_name
                    && snapshot.effort == session.effort
                    && snapshot.permission_mode == session.permission_mode
            }
            Self::Mcp(mcp) => snapshot.mcp == *mcp,
            Self::Services(services) => {
                snapshot.mcp == services.mcp
                    && snapshot.cron_total == services.cron_total
                    && snapshot.cron_enabled == services.cron_enabled
            }
        }
    }
}

/// 非快照 atoms 的同批发布值，保持原有错误隔离和 last-good 语义。
#[derive(Default)]
pub(super) struct ProjectionAtoms {
    pub(super) title: String,
    pub(super) projection_error: Option<String>,
    pub(super) plugin_error: Option<String>,
    pub(super) mcp_error: Option<String>,
    pub(super) thread_error: Option<String>,
    pub(super) has_more: bool,
    pub(super) threads: Vec<ThreadSummary>,
    pub(super) cron_jobs: Vec<CronJobSummary>,
    pub(super) cron: CronProjection,
    pub(super) files: Vec<String>,
    pub(super) file_epoch: Option<u64>,
    pub(super) hooks: Vec<HookSummary>,
    pub(super) plugins: Vec<PluginSummary>,
    pub(super) providers: Vec<ProviderSummary>,
    pub(super) mcp_servers: Vec<McpServerSummary>,
    pub(super) memory_entries: Vec<MemoryEntry>,
}

pub(super) enum ProjectionUpdate {
    All(Box<ProjectionAtoms>),
    Mcp(Vec<McpServerSummary>),
}

impl From<ProjectionAtoms> for ProjectionUpdate {
    fn from(atoms: ProjectionAtoms) -> Self {
        Self::All(Box::new(atoms))
    }
}

/// Cron 视图的查询序号校验与发布在同一临界区完成。
///
/// TUI 有多个 worker：若不串行化，「校验通过」与「写入 atom」之间可插入另一个
/// 发布者（接受更新的结果、推进已发布序号），旧响应随后覆盖新响应。周期整批与按需
/// 重读使用同一把锁，锁内没有 await。
static CRON_PUBLISH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_cron_publication() -> std::sync::MutexGuard<'static, ()> {
    CRON_PUBLISH_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 会话边界撤下 Cron 状态时的统一临界区：与所有 Cron 发布互斥，并使在途查询失效。
///
/// 只靠身份门（会话号/代次）不足以覆盖「发布者已过门、正在写值」的窗口：边界清空
/// 后它仍会写回旧作用域数据。这里让清场与发布共用同一把锁，并在锁内把最后已发布
/// 序号推进到当前查询序号，使所有在途查询返回时一律被提交门拒绝。
///
/// 锁序：本锁 → atom 写锁 / 能力事实锁。反向路径不存在（发布与能力事实写入都不
/// 获取本锁），因此不会与边界清场互相等待。
pub(crate) fn withdraw_cron_publications<R>(withdraw: impl FnOnce() -> R) -> R {
    let _publication = lock_cron_publication();
    super::invalidate_cron_queries();
    withdraw()
}

pub(super) fn commit_projection(
    src_client: Option<&AcpTuiClient>,
    expected: &ProjectionIdentity,
    patches: &[SnapshotPatch],
    atoms: impl Into<ProjectionUpdate>,
) -> bool {
    let atoms = atoms.into();
    // 窄发布只承载单一来源的结果：另一个来源的修订号变化不应淘汰它。整批采样
    // 同时携带两个来源，必须校验两个修订号。
    let narrow_mcp = matches!(atoms, ProjectionUpdate::Mcp(_));
    let _publication = lock_cron_publication();
    if !identity_is_current(src_client, expected, true, !narrow_mcp) {
        return false;
    }

    let snapshot_handle = SERVICE_SNAPSHOT.state();
    // 相同值连写句柄也不获取，保留原先 PartialEq 短路及无通知语义。
    let changed = {
        let snapshot = snapshot_handle.read();
        patches.iter().any(|patch| !patch.matches(&snapshot))
    };
    if changed {
        let mut snapshot = snapshot_handle.write();
        for patch in patches {
            match patch {
                SnapshotPatch::Cwd(cwd) => {
                    if snapshot.cwd != *cwd {
                        snapshot.cwd = cwd.clone();
                    }
                }
                SnapshotPatch::Process(process) => {
                    let cpu_percent = process.cpu_percent.round();
                    if snapshot.memory_mb != process.memory_mb {
                        snapshot.memory_mb = process.memory_mb;
                    }
                    if snapshot.cpu_percent != cpu_percent {
                        snapshot.cpu_percent = cpu_percent;
                    }
                }
                SnapshotPatch::Session(session) => {
                    apply_session_fields(
                        &mut snapshot,
                        &SessionFieldUpdate {
                            provider_name: Some(session.provider_name.clone()),
                            model_alias: Some(session.model_alias.clone()),
                            model_name: Some(session.model_name.clone()),
                            effort: Some(session.effort.clone()),
                        },
                    );
                    if snapshot.permission_mode != session.permission_mode {
                        snapshot.permission_mode = session.permission_mode.clone();
                    }
                }
                SnapshotPatch::Mcp(mcp) => {
                    if snapshot.mcp != *mcp {
                        snapshot.mcp = mcp.clone();
                    }
                }
                SnapshotPatch::Services(services) => {
                    if snapshot.mcp != services.mcp {
                        snapshot.mcp = services.mcp.clone();
                    }
                    if snapshot.cron_total != services.cron_total {
                        snapshot.cron_total = services.cron_total;
                    }
                    if snapshot.cron_enabled != services.cron_enabled {
                        snapshot.cron_enabled = services.cron_enabled;
                    }
                }
            }
        }
    }

    let atoms = match atoms {
        ProjectionUpdate::Mcp(servers) => {
            write_if_changed(&MCP_SERVERS.state(), servers);
            return true;
        }
        ProjectionUpdate::All(atoms) => *atoms,
    };
    // 整批采样总携带一份 Cron 观察（成功、失败或「没有可查询会话」）：通过提交门
    // 即为本来源的更新点，发布成功观察时顺带清除不比它新的能力否定。
    let cron_ready = atoms.cron.phase == crate::kit::atoms::CronProjectionPhase::Ready;
    write_if_changed(&CURRENT_SESSION_TITLE.state(), atoms.title);
    write_if_changed(&SERVICE_PROJECTION_ERROR.state(), atoms.projection_error);
    write_if_changed(&PLUGIN_PROJECTION_ERROR.state(), atoms.plugin_error);
    write_if_changed(&MCP_PROJECTION_ERROR.state(), atoms.mcp_error);
    write_if_changed(&THREAD_LIST_ERROR.state(), atoms.thread_error);
    write_if_changed(&THREAD_LIST_HAS_MORE.state(), atoms.has_more);
    write_if_changed(&THREAD_LIST.state(), atoms.threads);
    write_if_changed(&CRON_JOBS.state(), atoms.cron_jobs);
    write_if_changed(&CRON_PROJECTION.state(), atoms.cron);
    crate::kit::workspace_switch::with_local_epoch(|current| {
        if atoms.file_epoch == current {
            write_if_changed(&FILE_LIST.state(), atoms.files);
        }
    });
    write_if_changed(&HOOK_LIST.state(), atoms.hooks);
    write_if_changed(&PLUGIN_LIST.state(), atoms.plugins);
    write_if_changed(&PROVIDER_LIST.state(), atoms.providers);
    write_if_changed(&MCP_SERVERS.state(), atoms.mcp_servers);
    write_if_changed(&MEMORY_LIST.state(), atoms.memory_entries);
    // 通过门的成功观察证明能力仍在：清除不比本批旧的否定记录。更晚发起的否定早已
    // 推进已发布序号，本批根本到不了这里。
    if cron_ready {
        super::session_services::clear_cron_capability_denied_up_to(expected.cron_query_seq);
    }
    // 「写值 → 更新序号」：过门与推进之间没有 await，也不会重读自己的号位。
    super::accept_cron_query_seq(expected.cron_query_seq);
    true
}

/// 按需重读 Cron 计划后的窄发布入口。
///
/// 与 [`commit_projection`] 共用身份失效门：迟到结果不能覆盖当前视图，也不会
/// 清空它。只改本来源的快照计数与两个 Cron atom，不触碰其它投影。成功结果在
/// 同一临界区内清除不比它新的能力否定，然后推进已发布序号。
pub(super) fn publish_cron_projection(
    client: Option<&AcpTuiClient>,
    expected: &ProjectionIdentity,
    cron: CronProjection,
    jobs: Vec<CronJobSummary>,
) -> bool {
    // 校验与写入同一临界区：另一个重读/周期批不能在这两步之间插入并发布。
    let _publication = lock_cron_publication();
    // Cron 窄发布只校验 Cron 起始序号；MCP 动作刷新不应淘汰已发出的重读结果。
    if !identity_is_current(client, expected, false, true) {
        return false;
    }
    write_cron_publication(cron, jobs);
    // 只有**已接受**的成功结果才能清掉另一条读取路径留下的否定记录；更晚发起的
    // 拒绝必然已推进已发布序号，本批到不了这里。
    super::session_services::clear_cron_capability_denied_up_to(expected.cron_query_seq);
    super::accept_cron_query_seq(expected.cron_query_seq);
    true
}

/// 发布一次读取失败：在发布临界区内决定是否保留当前可读值。
///
/// 失败回退必须在锁内选值：重读在读到列表 A 之后可能被更晚开始的周期批抢先
/// 发布更新的列表 B；若在锁外克隆 A，重读会用旧列表覆盖 B。锁内读取当前
/// `CRON_JOBS`/`CRON_PROJECTION`，能保留的就是最新可读值。
///
/// 已确认的 `Unavailable`（能力关闭）优先保留：普通失败不得把它翻回可重试的
/// `Failed`，否则又会出现一次无意义的 `cron/list` 与重试入口。
///
/// 失败同样是本来源的一次更新：发布后推进已发布序号，使更早发起的查询失效。
pub(super) fn publish_cron_failure(
    client: Option<&AcpTuiClient>,
    expected: &ProjectionIdentity,
    error: String,
) -> bool {
    let _publication = lock_cron_publication();
    if !identity_is_current(client, expected, false, true) {
        return false;
    }
    let published = CRON_PROJECTION.state().read().clone();
    let same_scope = published.matches_scope(&expected.session_id, expected.bridge_reset);
    let (phase, error, jobs) =
        if same_scope && published.phase == crate::kit::atoms::CronProjectionPhase::Unavailable {
            (
                crate::kit::atoms::CronProjectionPhase::Unavailable,
                None,
                Vec::new(),
            )
        } else if same_scope && published.has_readable_jobs() {
            (
                crate::kit::atoms::CronProjectionPhase::Stale,
                Some(error),
                CRON_JOBS.state().read().clone(),
            )
        } else {
            (
                crate::kit::atoms::CronProjectionPhase::Failed,
                Some(error),
                Vec::new(),
            )
        };
    write_cron_publication(
        CronProjection {
            phase,
            error,
            session_id: expected.session_id.clone(),
            bridge_reset: expected.bridge_reset,
        },
        jobs,
    );
    super::accept_cron_query_seq(expected.cron_query_seq);
    true
}

/// 发布一次能力否定（`-32601`）：撤下列表、写入共享能力事实。
///
/// 否定事实与「不可用」发布在同一临界区内原子地接受或丢弃：只有本批通过发布门
/// 时才写入否定；被拒绝的迟到批次不留下任何持久副作用。
pub(super) fn publish_cron_capability_denied(
    client: Option<&AcpTuiClient>,
    expected: &ProjectionIdentity,
) -> bool {
    let _publication = lock_cron_publication();
    if !identity_is_current(client, expected, false, true) {
        return false;
    }
    write_cron_publication(
        CronProjection {
            phase: crate::kit::atoms::CronProjectionPhase::Unavailable,
            error: None,
            session_id: expected.session_id.clone(),
            bridge_reset: expected.bridge_reset,
        },
        Vec::new(),
    );
    // 过门后才会走到这里：能力事实与已发布序号属于同一次被接受的更新。
    // 重读只在有稳定会话实例时发起；缺失代次时没有可记录的实例身份，只撤下视图。
    if let Some(generation) = expected.session_generation.as_ref() {
        super::session_services::mark_cron_capability_denied(
            generation,
            expected.bridge_reset,
            expected.cron_query_seq,
        );
    }
    super::accept_cron_query_seq(expected.cron_query_seq);
    true
}

/// 写入一次 Cron 发布；调用方须持有 [`CRON_PUBLISH_LOCK`]。
fn write_cron_publication(cron: CronProjection, jobs: Vec<CronJobSummary>) {
    let total = jobs.len();
    let enabled = jobs.iter().filter(|job| job.enabled).count();
    let handle = SERVICE_SNAPSHOT.state();
    let changed = {
        let snapshot = handle.read();
        snapshot.cron_total != total || snapshot.cron_enabled != enabled
    };
    if changed {
        let mut snapshot = handle.write();
        if snapshot.cron_total != total {
            snapshot.cron_total = total;
        }
        if snapshot.cron_enabled != enabled {
            snapshot.cron_enabled = enabled;
        }
    }
    write_if_changed(&CRON_JOBS.state(), jobs);
    write_if_changed(&CRON_PROJECTION.state(), cron);
}

fn identity_is_current(
    client: Option<&AcpTuiClient>,
    expected: &ProjectionIdentity,
    check_mcp_revision: bool,
    check_cron_query: bool,
) -> bool {
    let current_cwd = ACTIVE_EXECUTION_CWD.state().read().clone();
    let current_session = ACTIVE_SESSION_ID.state().read().clone();
    let current_generation = client.and_then(AcpTuiClient::stable_session_identity);
    let current_scope = THREAD_BROWSER_SCOPE.get();
    let current_archived = THREAD_BROWSER_ARCHIVED.get();
    let current_page_count = THREAD_LIST_PAGE_COUNT.get();
    let current_bridge_reset = BRIDGE_RESET_COUNTER.get();
    current_cwd == expected.active_cwd
        && current_session == expected.session_id
        && current_generation == expected.session_generation
        && current_scope == expected.scope
        && current_archived == expected.archived
        && current_page_count == expected.page_count
        && current_bridge_reset == expected.bridge_reset
        && (!check_mcp_revision || super::mcp_revision() == expected.mcp_revision)
        && (!check_cron_query || expected.cron_query_seq > super::cron_published_seq())
}

fn write_if_changed<T>(state: &Handle<T>, next: T)
where
    T: PartialEq + Send + Sync + 'static,
{
    if *state.read() != next {
        *state.write() = next;
    }
}

#[cfg(test)]
#[path = "commit_test.rs"]
mod tests;

use crate::kit::atoms::ServiceSnapshot;

use crate::kit::atoms::ACTIVE_EXECUTION_CWD;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::CRON_JOBS;

use crate::kit::atoms::CRON_PROJECTION;

use crate::kit::atoms::CronProjection;

use crate::kit::atoms::CURRENT_SESSION_TITLE;

use crate::kit::atoms::FILE_LIST;

use crate::kit::atoms::HOOK_LIST;

use crate::kit::atoms::Handle;

use crate::kit::atoms::MCP_SERVERS;

use crate::kit::atoms::MCP_PROJECTION_ERROR;

use crate::kit::atoms::MEMORY_LIST;

use crate::kit::atoms::McpServerSummary;

use crate::kit::atoms::MemoryEntry;

use crate::kit::atoms::PLUGIN_LIST;

use crate::kit::atoms::PLUGIN_PROJECTION_ERROR;

use crate::kit::atoms::PROVIDER_LIST;

use crate::kit::atoms::PluginSummary;

use crate::kit::atoms::ProviderSummary;

use crate::kit::atoms::SERVICE_PROJECTION_ERROR;

use crate::kit::atoms::SERVICE_SNAPSHOT;

use crate::kit::atoms::THREAD_BROWSER_ARCHIVED;

use crate::kit::atoms::THREAD_BROWSER_SCOPE;

use crate::kit::atoms::THREAD_LIST;

use crate::kit::atoms::THREAD_LIST_ERROR;

use crate::kit::atoms::THREAD_LIST_HAS_MORE;

use crate::kit::atoms::THREAD_LIST_PAGE_COUNT;

use crate::kit::atoms::ThreadBrowserScope;

use crate::kit::atoms::ThreadSummary;

use crate::kit::atoms::CronJobSummary;

use crate::kit::atoms::HookSummary;

use crate::kit::atoms::McpStatusSnapshot;
