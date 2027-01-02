//! 异步压缩配置装配。
//!
//! [`load_compact_config`] 每轮从 ACP 的 `PeriConfig` 读取当前配置，
//! 应用环境覆盖后把通用配置交给 Agent 的 Compact 阶段。

/// 加载 compact 配置：`unwrap_or_default()` 后立即应用 env overrides。
///
/// [TRAP] env 优先级 DISABLE_COMPACT / DISABLE_AUTO_COMPACT / COMPACT_THRESHOLD 每轮
/// 重新读取（非 frozen），apply_env_overrides() 必须在 unwrap_or_default() 之后调用。
/// 环境变量名沿用既有命名以兼容外部脚本。
pub fn load_compact_config(
    peri_config: &crate::provider::PeriConfig,
) -> peri_acp_types::compact::CompactConfig {
    let mut compact_config = peri_config.config.compact.clone().unwrap_or_default();
    compact_config.apply_env_overrides();
    compact_config
}
