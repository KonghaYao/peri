//! Beta flag 注册表与投影/冻结值契约。
//!
//! 设计单一事实源：`docs/design/05-beta-flags.md`。flag **存在性**的唯一权威是本模块
//! 的 [`BETA_FLAGS`]（与 MetaHarness 常量表同址，集中声明）：settings 校验、装配方
//! 与 TUI 都从本表取值，消费方**不写字符串字面量**。当前注册 `coordinator-v1`、
//! `async-compact-v1` 与 `quest-mode`（均默认关闭）。新增 flag 仍按本契约接入。
//!
//! 边界（设计 §定位）：
//! - flag 不是通用配置：常态能力参数用各自领域的 typed 字段表达；
//! - flag 不是 MetaHarness：MetaHarness 关闭已默认装配的组件，flag 开启未默认启用
//!   的能力；两者都服从配置权威面，注册表与消费面独立；
//! - flag 不承载安全与数据兼容语义，也不做会话内热生效。
//!
//! 所有条目默认值**恒为 false**，注册表不得声明默认开启条目。
//!
//! [`BetaFlags`] 是 resolve 投影（`覆盖.get(id).unwrap_or(false)`）的载体：由合并后
//! settings 派生（`peri-config`），会话装配期读取一次后随冻结载体
//! （`peri_agent::session::FrozenContext`）传播——执行路径不重读配置、不解析 flag
//! 语义。

use std::collections::BTreeMap;

/// Beta flag 生效时机；声明必须与实际实现一致，并由 ConfigPanel 与文档呈现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BetaFlagLifecycle {
    /// 保存后新建会话生效：值随会话装配冻结，已运行会话不受影响。
    NewSession,
    /// 仅客户端启动时读取一次；修改后需重启客户端（若指令随会话冻结，还需新建会话）。
    Restart,
}

/// 注册表条目：稳定 id、canonical 描述与生效时机。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BetaFlag {
    /// 稳定 id（kebab-case）。
    pub id: &'static str,
    /// canonical 描述：面板 i18n key `beta-desc-<id>` 缺失时的回退文本。
    pub description: &'static str,
    /// 生效时机（面板与文档不得与此声明矛盾）。
    pub lifecycle: BetaFlagLifecycle,
}

/// `coordinator-v1`：Coordinator（含 Board）开关。
pub const COORDINATOR_V1: &str = "coordinator-v1";

/// `async-compact-v1`：实验性异步压缩开关。
pub const ASYNC_COMPACT_V1: &str = "async-compact-v1";

/// `quest-mode`：Quest 任务视图开关（已登记 ACP 注册表，由 TUI 启动时消费）。
pub const QUEST_MODE: &str = "quest-mode";

/// Beta flag 清单（顺序即 TUI 面板区块顺序，发布后保持稳定）。
///
/// `coordinator-v1` 默认关闭：开启后 Board 替换 TodoWrite，并激活 coordinator 模式，
/// 随新会话装配生效。
/// `async-compact-v1` 默认关闭：开启后自动压缩在软阈值尝试后台摘要，硬阈值由 Full
/// 兜底，随新会话装配生效。
/// `quest-mode` 默认关闭：开启后 TUI 显示 Quest 任务视图与新会话指令；TUI 在客户端
/// 启动时读取一次，修改后需重启客户端并新建会话。注册表只为 flag 提供身份与生效
/// 时机；装配方按冻结值消费，不在此处解释能力语义。
pub const BETA_FLAGS: &[BetaFlag] = &[
    BetaFlag {
        id: COORDINATOR_V1,
        description: "Coordinate agents on an embedded project Board.",
        lifecycle: BetaFlagLifecycle::NewSession,
    },
    BetaFlag {
        id: ASYNC_COMPACT_V1,
        description: "Run automatic compaction asynchronously with background summaries.",
        lifecycle: BetaFlagLifecycle::NewSession,
    },
    BetaFlag {
        id: QUEST_MODE,
        description: "Show the Quest task view and new-session commands.",
        lifecycle: BetaFlagLifecycle::Restart,
    },
];

/// 按稳定 id 查注册表，未知 id 按未覆盖处理。
pub fn find(id: &str) -> Option<&'static BetaFlag> {
    BETA_FLAGS.iter().find(|flag| flag.id == id)
}

/// 覆盖来源层（诊断用；`explain` 与装配期日志的事实源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BetaFlagOrigin {
    /// 值来自 global settings（含 global 独有键）。
    Global,
    /// 值来自 workspace settings（workspace 覆盖胜出）。
    Workspace,
}

/// 单个已覆盖 flag 的有效值与其来源层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BetaFlagValue {
    pub enabled: bool,
    pub origin: BetaFlagOrigin,
}

/// flag 有效值投影：`覆盖.get(id).unwrap_or(false)`。
///
/// 只承载**已覆盖**的已知 id；未覆盖与未知 id 一律按 false 处理（[`Self::is_enabled`]），
/// 因此「快照缺失」或「配置面不可用」都不会意外开启能力。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BetaFlags {
    overrides: BTreeMap<String, BetaFlagValue>,
}

impl BetaFlags {
    /// 由已校验的条目构造。键逐字保留，TUI 本地 flag 也共用这份投影。
    pub fn from_values(entries: impl IntoIterator<Item = (String, BetaFlagValue)>) -> Self {
        Self {
            overrides: entries.into_iter().collect(),
        }
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.value(id).is_some_and(|value| value.enabled)
    }

    /// 已覆盖条目的值（未覆盖返回 `None`，与「显式 false」区分）。
    pub fn value(&self, id: &str) -> Option<BetaFlagValue> {
        self.overrides.get(id).copied()
    }

    /// 已覆盖条目（含值）的只读快照，按 id 稳定顺序（持久化编码与诊断消费）。
    pub fn overrides(&self) -> impl Iterator<Item = (&str, BetaFlagValue)> {
        self.overrides
            .iter()
            .map(|(id, value)| (id.as_str(), *value))
    }

    /// 生效条目（`enabled == true`）的 id 与来源层，按 id 稳定顺序。
    pub fn enabled(&self) -> impl Iterator<Item = (&str, BetaFlagOrigin)> {
        self.overrides
            .iter()
            .filter(|(_, value)| value.enabled)
            .map(|(id, value)| (id.as_str(), value.origin))
    }

    pub fn is_empty(&self) -> bool {
        self.overrides.is_empty()
    }
}

#[cfg(test)]
#[path = "beta_flags_test.rs"]
mod tests;
