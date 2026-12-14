//! Session history negotiation, paging and viewport state.

use super::{AtomStatic, OnceLock, UnboundedSender};

/// 历史页请求通道——滚动触发（message_area）→ history_page_consumer。
///
/// 与 `THREAD_LOAD_TX` 刻意分开：历史页是只读浏览，不参与会话装配、生命周期锁与
/// load reservation（未取 reservation 的请求不会阻塞提交，也不会改会话绑定）。
pub static HISTORY_PAGES_TX: OnceLock<
    UnboundedSender<crate::kit::history_page_consumer::HistoryPageRequest>,
> = OnceLock::new();

/// S5.4 窗口请求通道（open/page/seek）；与旧分页通道独立。
pub static HISTORY_WINDOW_TX: OnceLock<
    UnboundedSender<crate::kit::history_page_consumer::WindowConsumerRequest>,
> = OnceLock::new();

/// 历史分页浏览状态（快照身份 / 下一游标 / 在途请求）。
///
/// 写入方只有三处：初始 load 响应（`note_initial_cursor`）、触发侧认领在途请求、
/// 消费侧结算（成功推进游标 / 失败记录原因）。会话边界由
/// `project_session_boundary` 清空——它同时清空 committed，两者必须同源。
pub(crate) static HISTORY_PAGING: AtomStatic<crate::kit::history_paging::HistoryPagingState> =
    AtomStatic::new(crate::kit::history_paging::HistoryPagingState::default);

/// S5 窗口开关：atom 初值 false；启动时由 beta 读取写入（未配置视为开启，显式 false 关闭）。
/// 只有它与连接能力同时为真才走 `historyWindowV1`。
pub static HISTORY_WINDOW_V1: AtomStatic<bool> = AtomStatic::new(|| false);
/// 当前连接是否协商 `peri.historyWindowV1`（initialize 响应写入；未回显一律 fail-closed）。
pub static HISTORY_WINDOW_CAPABLE: AtomStatic<bool> = AtomStatic::new(|| false);
/// H5a 本地 V2 beta（`history-v2`，默认关闭）；启动时由配置写入。
pub static HISTORY_V2: AtomStatic<bool> = AtomStatic::new(|| false);
/// 当前连接是否由服务端选择 History V2（initialize 回显；未回显一律 false）。
pub static HISTORY_V2_CAPABLE: AtomStatic<bool> = AtomStatic::new(|| false);
/// 协商后的 V2 预算；未协商时保留协议默认值。
pub static HISTORY_V2_LIMITS: AtomStatic<peri_acp_types::history_v2::HistoryLimits> =
    AtomStatic::new(peri_acp_types::history_v2::HistoryLimits::default);
/// V2 唯一历史状态（initial 首屏准入；H5b 的页合并扩展同一结构）。
pub static HISTORY_V2_STATE: AtomStatic<crate::kit::history_v2::HistoryV2State> =
    AtomStatic::new(crate::kit::history_v2::HistoryV2State::default);
/// H5c：V2 出站队列。所有 V2 RPC（initial/open/page/seek/body/close）共用。
///
/// 用可替换的 `Mutex<Option<_>>` 而不是 `OnceLock`：队列属于连接且允许在测试/
/// 重建连接时安装新的调度器；requestKey 的入队顺序由 `history_v2::outbound` 的
/// 临界区保证，不依赖本容器。
pub(crate) type HistoryV2Sender =
    UnboundedSender<crate::kit::history_v2::outbound::OutboundCommand>;

pub(crate) static HISTORY_V2_TX: std::sync::Mutex<Option<HistoryV2Sender>> =
    std::sync::Mutex::new(None);

/// 当前连接的 V2 调度器发送端；未安装时为 `None`。
pub(crate) fn history_v2_tx() -> Option<HistoryV2Sender> {
    HISTORY_V2_TX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}
/// H5c：V2 requestKey 的本地单调解码器；initial 接纳时以服务端回显的键播种。
pub(crate) static HISTORY_V2_NEXT_KEY: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// H5c：`committed` 前缀里由 V2 窗口投影出的展示单元数。V2 更新只替换这段前缀，
/// 其后是 live 事件追加的内容；桥接 reset 时归零。
pub static HISTORY_V2_PREFIX_LEN: AtomStatic<usize> = AtomStatic::new(|| 0);
/// H5c：上次投影的导航代次。代次变化（seek/reopen）时连同 live 尾部一起重建。
pub static HISTORY_V2_VIEW_EPOCH: AtomStatic<u64> = AtomStatic::new(|| 0);
/// H5c：History V2 视图代次。reset/rewind 时递增；已入队的旧视图携带旧代次，
/// 桥接据此丢弃，不得覆盖 reset 后的回填内容。
pub static HISTORY_V2_VIEW_GENERATION: AtomStatic<u64> = AtomStatic::new(|| 0);
/// 桥接窗口当前代次；consumer 用它给页请求盖代次。
pub static HISTORY_WINDOW_GENERATION: AtomStatic<u64> = AtomStatic::new(|| 0);
/// S5.4 consumer 侧窗口请求/在途/待合并状态。
pub(crate) static HISTORY_WINDOW_PAGING: AtomStatic<
    crate::kit::history_page_consumer::WindowPagingState,
> = AtomStatic::new(crate::kit::history_page_consumer::WindowPagingState::default);
/// S5.6 窗口视口身份（桥接侧锚点，不按行号补偿）。
pub static WINDOW_VIEWPORT: AtomStatic<Option<crate::kit::history_window::WindowViewport>> =
    AtomStatic::new(|| None);
/// 窗口页合并后发布的渲染单元身份 → 持久条目映射（真实视口发布用）。
pub static WINDOW_UNIT_KEYS: AtomStatic<Vec<crate::kit::history_window::WindowUnitMapping>> =
    AtomStatic::new(Vec::new);
/// 缺口重读候选（桥接发布；滚动按方向消费）。
pub(crate) static WINDOW_GAP_REQUEST: AtomStatic<
    Vec<crate::kit::history_paging::WindowGapRequest>,
> = AtomStatic::new(Vec::new);
/// 结构性释放代次：递增后渲染侧清空 slot/index 缓存。
pub static STRUCTURAL_EPOCH: AtomStatic<u64> = AtomStatic::new(|| 0);
/// 渲染侧已处理的结构性代次。
pub static RENDER_ACHIEVED_EPOCH: AtomStatic<u64> = AtomStatic::new(|| 0);
/// 渲染侧当前 retained 缓存字节（诊断）。
pub static TUI_RENDER_CACHE_BYTES: AtomStatic<usize> = AtomStatic::new(|| 0);
/// 占位 note hash → 详情描述符（由桥接发布；事件层据此打开详情）。
pub static HISTORY_DETAIL_TARGETS: AtomStatic<
    Vec<crate::kit::history_window::HistoryDetailTarget>,
> = AtomStatic::new(Vec::new);
/// inherited 未分段读取的显式提示（None = 无提示）。
pub static HISTORY_INHERITED_NOTICE: AtomStatic<Option<String>> = AtomStatic::new(|| None);
/// S7.3 当前详情窗口（只保留有界 chunks）。
pub static HISTORY_DETAIL: AtomStatic<
    Option<crate::kit::panels::history_detail::HistoryDetailWindow>,
> = AtomStatic::new(|| None);
/// 窗口诊断（释放/淘汰/预留账目）。
pub static HISTORY_WINDOW_STATS: AtomStatic<crate::kit::history_window::HistoryWindowDiagnostics> =
    AtomStatic::new(Default::default);

/// 更早历史并入窗口的代数——桥接任务每次成功并入一页时 +1。
///
/// 这是桥接侧对渲染侧唯一的并合事实：它**只表达「发生过一次并合」**，不携带任何
/// 槽位号（桥接 `committed` 槽位与发布后渲染槽位是两把尺子，曾经用槽位包络跨层传递
/// 导致过补偿，见 `.recon/S7d-verification.md` §5.1）。渲染侧 `Transcript::prepare`
/// 把它与「本次快照发布」配对后，用**锚点身份重定位**（`message_area::viewport_anchor`）
/// 换算视口目标偏移；只有翻页会改它，流式追加不会。
pub static HISTORY_PREPEND_EPOCH: AtomStatic<u64> = AtomStatic::new(|| 0);
