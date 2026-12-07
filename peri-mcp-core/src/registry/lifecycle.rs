//! Registry 生命周期状态读取（设计 §3.3）。

use crate::registry::types::RegistryOfficialMeta;
use serde_json::Value;
use std::collections::HashMap;

/// 官方元数据键。
pub const OFFICIAL_META_KEY: &str = "io.modelcontextprotocol.registry/official";

/// 目录生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryLifecycleStatus {
    Active,
    Deprecated,
    Deleted,
    /// 官方元数据缺失。
    Unspecified,
    /// 有官方元数据但 status 未知；保留原字符串。
    Unknown(String),
}

impl RegistryLifecycleStatus {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Active => "active",
            Self::Deprecated => "deprecated",
            Self::Deleted => "deleted",
            Self::Unspecified => "unspecified",
            Self::Unknown(raw) => raw.as_str(),
        }
    }

    /// 新装禁止（deleted）。
    pub fn blocks_install(&self) -> bool {
        matches!(self, Self::Deleted)
    }

    /// 默认不装，但历史页可明确确认后安装。
    pub fn is_deprecated(&self) -> bool {
        matches!(self, Self::Deprecated)
    }
}

/// 从外层 `_meta` 取出官方生命周期对象。
pub fn official_meta(
    meta: Option<&HashMap<String, Value>>,
) -> Option<RegistryOfficialMeta> {
    let value = meta?.get(OFFICIAL_META_KEY)?;
    serde_json::from_value(value.clone()).ok()
}

/// 解析生命周期：无官方元数据 → Unspecified；未知 status → Unknown(原值)。
pub fn parse_lifecycle_status(meta: Option<&HashMap<String, Value>>) -> RegistryLifecycleStatus {
    let Some(official) = official_meta(meta) else {
        return RegistryLifecycleStatus::Unspecified;
    };
    match official.status.as_deref() {
        None => RegistryLifecycleStatus::Unspecified,
        Some("active") => RegistryLifecycleStatus::Active,
        Some("deprecated") => RegistryLifecycleStatus::Deprecated,
        Some("deleted") => RegistryLifecycleStatus::Deleted,
        Some(other) => RegistryLifecycleStatus::Unknown(other.to_string()),
    }
}
