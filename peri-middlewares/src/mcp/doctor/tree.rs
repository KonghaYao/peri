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
    /// 实例级传输；只有实例根节点携带，子检查项继承父实例。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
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
    // 构造器逐项对应节点字段，拆成 builder 只是把同一批参数换个位置。
    #[allow(clippy::too_many_arguments)]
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
            transport: None,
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
            transport: None,
            status,
            blocking,
            message: message.as_ref().to_string(),
            remediation: None,
            observed_at: observed_at.as_ref().to_string(),
            mode,
            children,
        }
    }

    /// 实例根节点标注传输方式，报告层不再把 scope/transport 拼进 message。
    pub fn with_transport(mut self, transport: impl Into<String>) -> Self {
        self.transport = Some(transport.into());
        self
    }
}

/// 聚合子节点状态。
///
/// `Unknown` 表示「本轮没查」，不能盖过已经确认的 `Pass`——否则静态模式下
/// 每个实例都会因为连接/下载未探测而显示未知。`Skip` 仍优先于 `Pass`，
/// 表示整组检查未完成（例如实例被禁用）。
pub(super) fn aggregate_status(children: &[DiagnosticNode]) -> DiagnosticStatus {
    if children.iter().any(|c| c.status == DiagnosticStatus::Fail) {
        return DiagnosticStatus::Fail;
    }
    if children.iter().any(|c| c.status == DiagnosticStatus::Warn) {
        return DiagnosticStatus::Warn;
    }
    let has_pass = children.iter().any(|c| c.status == DiagnosticStatus::Pass);
    let has_skip = children.iter().any(|c| c.status == DiagnosticStatus::Skip);
    if has_pass {
        return if has_skip {
            DiagnosticStatus::Skip
        } else {
            DiagnosticStatus::Pass
        };
    }
    if children
        .iter()
        .any(|c| c.status == DiagnosticStatus::Unknown)
    {
        return DiagnosticStatus::Unknown;
    }
    if has_skip {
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
        self.roots.iter().any(|r| r.blocking) || self.roots.iter().any(node_has_blocking)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn node(status: DiagnosticStatus) -> DiagnosticNode {
        DiagnosticNode::leaf(
            "check",
            Some("alpha"),
            None,
            status,
            false,
            "message",
            None,
            "now",
            DiagnosticMode::Static,
        )
    }

    #[test]
    fn unknown_does_not_mask_confirmed_pass() {
        let children = [
            node(DiagnosticStatus::Pass),
            node(DiagnosticStatus::Unknown),
        ];
        assert_eq!(aggregate_status(&children), DiagnosticStatus::Pass);
    }

    #[test]
    fn skip_still_marks_group_incomplete() {
        let children = [
            node(DiagnosticStatus::Pass),
            node(DiagnosticStatus::Skip),
            node(DiagnosticStatus::Unknown),
        ];
        assert_eq!(aggregate_status(&children), DiagnosticStatus::Skip);
    }

    #[test]
    fn unknown_only_group_stays_unknown() {
        assert_eq!(
            aggregate_status(&[node(DiagnosticStatus::Unknown)]),
            DiagnosticStatus::Unknown
        );
    }

    #[test]
    fn fail_and_warn_still_dominate() {
        assert_eq!(
            aggregate_status(&[
                node(DiagnosticStatus::Fail),
                node(DiagnosticStatus::Pass),
                node(DiagnosticStatus::Unknown),
            ]),
            DiagnosticStatus::Fail
        );
        assert_eq!(
            aggregate_status(&[
                node(DiagnosticStatus::Warn),
                node(DiagnosticStatus::Pass),
                node(DiagnosticStatus::Unknown),
            ]),
            DiagnosticStatus::Warn
        );
    }
}
