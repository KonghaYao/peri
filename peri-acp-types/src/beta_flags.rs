//! Beta flag 注册表与投影/冻结值契约。
//!
//! 设计单一事实源：`docs/design/05-beta-flags.md`。flag **存在性**的唯一权威是本模块
//! 的 [`BETA_FLAGS`]（与 MetaHarness 常量表同址，集中声明）：settings 校验、装配方
//! 与 TUI 都从本表取值，消费方**不写字符串字面量**。当前注册 `coordinator-v1`
//! （默认关闭）；旧 `kanban-v1` 只作为 legacy 别名保留一个发布周期，由 [`canonical_id`]
//! 归一化。已转正的 `full-async-tools` 不再保留条目，新增 flag 仍按本契约接入。
//!
//! 边界（设计 §定位）：
//! - flag 不是通用配置：常态能力参数用各自领域的 typed 字段表达；
//! - flag 不是 MetaHarness：MetaHarness 关闭已默认装配的组件，flag 开启未默认启用
//!   的能力；两者都服从配置权威面，注册表与消费面独立；
//! - flag 不承载安全与数据兼容语义，也不做会话内热生效；唯一例外是
//!   `coordinator-v1` 在 restore / fork 构造新会话生命周期时按当前配置重判。
//!
//! 所有条目默认值**恒为 false**，注册表不得声明默认开启条目。
//!
//! [`BetaFlags`] 是 resolve 投影（`覆盖.get(id).unwrap_or(false)`）的载体：由合并后
//! settings 派生（`peri-config`），会话装配期读取一次后随冻结载体
//! （`peri_agent::session::FrozenContext`）传播——执行路径不重读配置、不解析 flag
//! 语义。restore / fork 时 `coordinator-v1` 例外地从当前配置重取，其余条目仍用
//! 冻结值；当前显式/部署关闭集最后合入且不能由重判撤销（见设计 §消费契约）。

use std::collections::BTreeMap;

/// 注册表条目：稳定 id 与 canonical 描述。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BetaFlag {
    /// 稳定 id（kebab-case）。本次为一次性迁移：`kanban-v1` → `coordinator-v1`；
    /// 旧 id 只作为 legacy 别名保留一个发布周期，之后删除。
    pub id: &'static str,
    /// canonical 描述：面板 i18n key `beta-desc-<id>` 缺失时的回退文本。
    pub description: &'static str,
}

/// `coordinator-v1`：Coordinator（含 Kanban）开关。
pub const COORDINATOR_V1: &str = "coordinator-v1";

/// 旧 `kanban-v1`：只作为 legacy 别名保留一个发布周期，不再出现在 [`BETA_FLAGS`]。
pub const LEGACY_KANBAN_V1: &str = "kanban-v1";

/// flag id 的唯一别名归一化入口：旧 id → 新 id。
///
/// 配置迁移、[`BetaFlags::from_values`]、[`find`] 与 `is_known` 都经本函数；
/// 不新增第二份映射。未知 id 返回 `None`。
#[must_use]
pub fn canonical_id(id: &str) -> Option<&'static str> {
    match id {
        COORDINATOR_V1 | LEGACY_KANBAN_V1 => Some(COORDINATOR_V1),
        _ => None,
    }
}

/// Beta flag 清单（顺序即 TUI 面板区块顺序，发布后保持稳定）。
///
/// `coordinator-v1` 默认关闭：开启后 Kanban 替换 TodoWrite，并激活 coordinator 模式。
/// 注册表只为 flag 提供身份；装配方按冻结值消费，不在此处解释能力语义。
pub const BETA_FLAGS: &[BetaFlag] = &[BetaFlag {
    id: COORDINATOR_V1,
    description: "Workspace kanban board (goal -> task -> item) for coordinator mode.",
}];

/// 按 id 查注册表条目；旧 `kanban-v1` 归一化后仍解析到新条目。
///
/// 未知 id 不是错误，按未覆盖处理。
pub fn find(id: &str) -> Option<&'static BetaFlag> {
    let canonical = canonical_id(id)?;
    BETA_FLAGS.iter().find(|flag| flag.id == canonical)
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
    /// 从已覆盖条目构造：旧 `kanban-v1` 归一化为 `coordinator-v1`，双键时新键胜出。
    pub fn from_values(entries: impl IntoIterator<Item = (String, BetaFlagValue)>) -> Self {
        let mut overrides = BTreeMap::new();
        for (id, value) in entries {
            if id == LEGACY_KANBAN_V1 && overrides.contains_key(COORDINATOR_V1) {
                continue;
            }
            let canonical = canonical_id(&id).unwrap_or(&id).to_string();
            overrides.insert(canonical, value);
        }
        Self { overrides }
    }

    /// 有效值：未覆盖、未知 id 与空投影一律 false；旧 id 读取归一化到新 id。
    pub fn is_enabled(&self, id: &str) -> bool {
        self.value(id).is_some_and(|value| value.enabled)
    }

    /// 已覆盖条目的值（未覆盖返回 `None`，与「显式 false」区分）。
    ///
    /// 读取旧 `kanban-v1` 时回退到规范 id，便于旧配置校验。
    pub fn value(&self, id: &str) -> Option<BetaFlagValue> {
        let canonical = canonical_id(id).unwrap_or(id);
        self.overrides.get(canonical).copied()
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
