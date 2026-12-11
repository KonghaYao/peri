//! Beta flag 有效值投影（`ConfigurationSnapshot::flags()`）。
//!
//! 规则（设计 §配置面接入）：
//! - 合并：global 与 workspace 逐 key 覆盖（workspace 同名键胜出），显式 false 可
//!   关闭 global 的 true；差异提取与 MetaHarness 同款（见 `app::AppConfig`）。
//! - 校验：键必须在注册表内；未知键在解析后剔除并 warn，不进入本投影。
//! - 投影：由**合并后 settings** 派生；未覆盖与未知 id 一律 false。
//!
//! 类型 [`BetaFlags`] 定义在契约 crate（`peri-acp-types`）：它同时是会话冻结载体
//! （`FrozenContext`）的成员，消费方不重新解析 flag 语义。ACP 注册表当前为
//! `coordinator-v1`；旧 `kanban-v1` 经 `canonical_id` 归一化为同一 flag，只保留一个
//! 发布周期。[`is_known`] 同时接受 TUI 本地键 `history-window-v1` 与 `history-v2`。

use crate::app::PeriConfig;

pub use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, BetaFlags};

/// TUI 本地 beta：历史窗口 V1。`BetaFlags` 投影不改变「未覆盖 = false」的注册表语义；
/// TUI 启动读取按发布启用绑定 S7 把**未配置视为开启**，只有显式 `false` 关闭。
/// 仍需服务端 `peri.historyWindowV1` 协商能力同时为真。键使用现有 kebab-case 风格。
pub const HISTORY_WINDOW_V1: &str = "history-window-v1";

/// TUI 本地 beta：History V2（统一 initial + `_peri/history`）。默认关闭；只有显式
/// `true` 才在 initialize 中请求 `peri.history`。开启但未选中 V2 时启动显式失败
/// （fail-closed），不会静默回退；因此该键只控制「是否尝试协商」，不是能力事实。
pub const HISTORY_V2: &str = "history-v2";

/// beta 键是否被接受：ACP 注册表（含旧 `kanban-v1` 别名）+ 本 crate 的 TUI 本地 beta。
#[must_use]
pub fn is_known(id: &str) -> bool {
    id == HISTORY_WINDOW_V1 || id == HISTORY_V2 || peri_acp_types::beta_flags::find(id).is_some()
}

/// 由合并后 settings 派生有效值，并标注每个覆盖的**来源层**（诊断用）。
///
/// `global` 是同一 scope 的 global 层：值与 global 相同的键归属 Global，其余
/// （workspace 覆盖、或 workspace 独有键）归属 Workspace。同一 key 在两层取相同值
/// 时报告 Global——它不影响有效值，只影响诊断口径。
pub(crate) fn resolve(global: &PeriConfig, merged: &PeriConfig) -> BetaFlags {
    let mut entries = std::collections::BTreeMap::new();
    for (id, enabled) in &merged.config.betas.overrides {
        let canonical = peri_acp_types::beta_flags::canonical_id(id)
            .unwrap_or(id)
            .to_string();
        if id == peri_acp_types::beta_flags::LEGACY_KANBAN_V1
            && merged
                .config
                .betas
                .overrides
                .contains_key(peri_acp_types::beta_flags::COORDINATOR_V1)
        {
            continue;
        }
        let origin = match global.config.betas.get(&canonical) {
            Some(global_value) if global_value == *enabled => BetaFlagOrigin::Global,
            _ => BetaFlagOrigin::Workspace,
        };
        entries.insert(
            canonical,
            BetaFlagValue {
                enabled: *enabled,
                origin,
            },
        );
    }
    BetaFlags::from_values(entries)
}

/// 只有合并视图（没有可对照的 global 层）时的投影。
///
/// 来源层在这里无法判定（合并结果本身不携带它），全部按
/// [`BetaFlagOrigin::Global`] 标注——它只出现在无来源层对照的遗留/测试构造路径，
/// 不影响有效值与消费语义。生产新建会话走 [`crate::settings::ConfigSource::beta_flags`]
/// （由快照投影，来源层可判）。
#[must_use]
pub fn from_merged(merged: &PeriConfig) -> BetaFlags {
    resolve(merged, merged)
}

#[cfg(test)]
#[path = "betas_test.rs"]
mod tests;
