//! Doctor 诊断树节点与报告（设计 §9）。

use serde::Serialize;

/// 诊断模式：静态与主动结果分开。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticMode {
    Static,
    Deep,
}

/// 检查项状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticStatus {
    Pass,
    Warn,
    Fail,
    Unknown,
    Skip,
}

/// 实例作用域（来自运行时 `ConfigSource`，缺省为 unknown）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticScope {
    Global,
    Project,
    Plugin,
    Builtin,
    Acp,
    WorkspaceRemote,
    Unknown,
}

/// 共享诊断树节点：稳定 id、实例、作用域、状态、阻塞、脱敏说明、修复、观测时间、子节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticNode {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<DiagnosticScope>,
    pub status: DiagnosticStatus,
    pub blocking: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
    pub observed_at: String,
    pub mode: DiagnosticMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<DiagnosticNode>,
}

impl DiagnosticNode {
    pub fn leaf(
        id: impl AsRef<str>,
        instance: Option<&str>,
        scope: Option<DiagnosticScope>,
        status: DiagnosticStatus,
        blocking: bool,
        message: impl AsRef<str>,
        remediation: Option<String>,
        observed_at: impl AsRef<str>,
        mode: DiagnosticMode,
    ) -> Self {
        Self {
            id: id.as_ref().to_string(),
            instance: instance.map(str::to_string),
            scope,
            status,
            blocking,
            message: message.as_ref().to_string(),
            remediation,
            observed_at: observed_at.as_ref().to_string(),
            mode,
            children: Vec::new(),
        }
    }

    pub fn group(
        id: impl AsRef<str>,
        instance: Option<&str>,
        scope: Option<DiagnosticScope>,
        message: impl AsRef<str>,
        observed_at: impl AsRef<str>,
        mode: DiagnosticMode,
        children: Vec<DiagnosticNode>,
    ) -> Self {
        let blocking = children.iter().any(|c| c.blocking);
        let status = aggregate_status(&children);
        Self {
            id: id.as_ref().to_string(),
            instance: instance.map(str::to_string),
            scope,
            status,
            blocking,
            message: message.as_ref().to_string(),
            remediation: None,
            observed_at: observed_at.as_ref().to_string(),
            mode,
            children,
        }
    }
}

fn aggregate_status(children: &[DiagnosticNode]) -> DiagnosticStatus {
    if children.iter().any(|c| c.status == DiagnosticStatus::Fail) {
        return DiagnosticStatus::Fail;
    }
    if children.iter().any(|c| c.status == DiagnosticStatus::Warn) {
        return DiagnosticStatus::Warn;
    }
    if children.iter().any(|c| c.status == DiagnosticStatus::Unknown) {
        return DiagnosticStatus::Unknown;
    }
    if children.iter().any(|c| c.status == DiagnosticStatus::Skip)
        && children
            .iter()
            .all(|c| matches!(c.status, DiagnosticStatus::Skip | DiagnosticStatus::Pass))
    {
        return DiagnosticStatus::Skip;
    }
    DiagnosticStatus::Pass
}

/// 一次诊断的根报告（CLI / TUI 共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticReport {
    pub mode: DiagnosticMode,
    pub observed_at: String,
    pub roots: Vec<DiagnosticNode>,
}

impl DiagnosticReport {
    /// 是否存在阻塞项（Doctor CLI 退出码用）。
    #[must_use]
    pub fn has_blocking(&self) -> bool {
        self.roots.iter().any(|r| r.blocking)
            || self.roots.iter().any(|r| node_has_blocking(r))
    }

    /// 序列化为脱敏 JSON（节点本身不含秘密值）。
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }
}

fn node_has_blocking(node: &DiagnosticNode) -> bool {
    node.blocking || node.children.iter().any(node_has_blocking)
}
