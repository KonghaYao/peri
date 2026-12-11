//! v2 面板系统共享类型。

// ─── PanelKind ──────────────────────────────────────────────────────────────

/// 穷举所有面板类型（编译时完整性保证）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelKind {
    Model,
    Login,
    Agent,
    Hooks,
    Config,
    ThreadBrowser,
    Mcp,
    Plugin,
    Cron,
    Status,
    Memory,
    Tasks,
    Workflow,
    AskUser,
    Theme,
    /// §6.7 subagent 详情 pane——焦点在 subagent 行按 Enter 打开（嵌套消息
    /// 不铺入主时间轴）。
    SubAgentDetail,
    /// 后台 shell 任务详情（由底栏 bg 行点击打开）。
    ShellDetail,
    /// 当前 session 的 Goal 只读详情（由状态栏 goal 段点击打开）。
    Goal,
    /// 超大历史条目详情（占位 note 焦点/点击后 Enter 打开）。
    HistoryDetail,
    /// 聊天中的 Mermaid 图详情：概览、分组、全图与源码。
    MermaidDiagram,
    /// 工作区 Kanban 只读看板（goal → task → item）。
    Kanban,
}

// ─── EventResult ────────────────────────────────────────────────────────────

/// 面板事件处理返回值
#[derive(Debug, PartialEq)]
pub enum EventResult {
    /// 事件已被消费，无需进一步处理
    Consumed,
    /// 事件未被消费，继续传递给后续处理器
    NotConsumed,
    /// 请求关闭当前面板
    ClosePanel,
    /// 请求打开另一个面板（用于面板间导航）
    OpenPanel(PanelKind),
    /// 请求打开指定 Thread（ThreadBrowser 专用）
    OpenThread(String),
}
