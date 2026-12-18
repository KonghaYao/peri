//! 执行面差异配置（`ExecutionProfile`）。
//!
//! Workflow 与 Board 共享
//! [`WorkflowAgentExecutor`](crate::agent::workflow::WorkflowAgentExecutor)，
//! 差异只经 [`ExecutionProfile`] 注入（`WorkflowAgentContext::profile`）：
//! 事件发布、子会话准入、输出协议、协议工具终止与取消令牌。
//! [`AgentExecutor`](peri_acp_types::workflow::AgentExecutor) 公共契约不随本配置改变。

use std::collections::HashSet;
use std::fmt;

use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};
use tokio_util::sync::CancellationToken;

use crate::agent::workflow::factory::WorkflowPublishHook;

/// 一次 Workflow/Board 子执行的行为配置。
///
/// 默认值对应普通 Workflow 执行：不向父会话发布事件、不执行宿主特有准入、
/// 输出使用 workflow handoff envelope、取消令牌由执行器内部创建。
#[derive(Clone, Default)]
pub struct ExecutionProfile {
    /// 父会话控制面发布钩子（`None` = 事件仅内部消费，不发布到父会话）。
    pub publication: Option<WorkflowPublishHook>,
    /// 子会话准入策略。
    pub child: ChildProfile,
    /// 输出协议（prompt 封装与结果提取）。
    pub output: OutputMode,
    /// 宿主注入协议工具的终止语义与 stop 提醒。
    pub protocol_tools: ProtocolTools,
    /// 外部取消令牌（`None` = 执行器创建内部令牌）。
    pub cancel: Option<CancellationToken>,
}

impl fmt::Debug for ExecutionProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExecutionProfile")
            .field("publication_enabled", &self.publication.is_some())
            .field("child", &self.child)
            .field("output", &self.output)
            .field("protocol_tools", &self.protocol_tools)
            .field("cancel_present", &self.cancel.is_some())
            .finish()
    }
}

impl ExecutionProfile {
    /// 本次执行的取消令牌；未显式注入时创建新的内部令牌。
    #[must_use]
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone().unwrap_or_default()
    }
}

/// 子会话准入配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChildProfile {
    /// 准入策略。
    pub admit: ChildAdmit,
}

/// 子会话启动前的宿主特有准入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChildAdmit {
    /// 不执行额外准入（普通 Workflow）。
    #[default]
    None,
    /// 将隐藏子会话注册为本地 MCP 池中的 Board worker。
    Board,
}

/// 输出协议模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputMode {
    /// 普通 Workflow：注入 `<workflow-result>` handoff 协议并按 envelope 提取结果。
    #[default]
    Envelope,
    /// Board 等原始文本消费者：不改写 prompt，提取最新可见 assistant 文本。
    Raw,
}

impl OutputMode {
    /// 按输出协议封装初始 prompt；`Raw` 原样返回。
    #[must_use]
    pub fn wrap_prompt(self, prompt: &str) -> String {
        match self {
            Self::Envelope => crate::agent::workflow::agent::report::assignment_prompt(prompt),
            Self::Raw => prompt.to_owned(),
        }
    }
}

/// 宿主注入协议工具的终止配置。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProtocolTools {
    /// 成功后终止本次 run 的工具范围。
    pub terminating: TerminatingTools,
    /// 终止时入队的 stop 提醒。
    pub stop_reminder: StopReminder,
}

/// 哪些宿主注入协议工具成功后终止本次 run。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TerminatingTools {
    /// 任何经 `execute_with_tools` 注入的协议工具都终止（共享执行器既有语义）。
    #[default]
    AllInjected,
    /// 仅列出的工具名终止；未注入的名字不会触发停止。
    Named(Vec<String>),
}

impl TerminatingTools {
    /// 结合本次注入的协议工具名，解析实际需要终止的集合。
    #[must_use]
    pub fn select(&self, injected: &HashSet<String>) -> HashSet<String> {
        match self {
            Self::AllInjected => injected.clone(),
            Self::Named(names) => names
                .iter()
                .filter(|name| injected.contains(*name))
                .cloned()
                .collect(),
        }
    }
}

/// 协议工具成功提交后写入运行中消息队列的受信 stop 提醒。
#[derive(Debug, Clone, PartialEq)]
pub struct StopReminder {
    pub category: ReminderCategory,
    pub source: String,
    pub kind: String,
    pub severity: ReminderSeverity,
    pub delivery: ReminderDelivery,
    pub body: String,
    pub summary: Option<String>,
    pub metadata: serde_json::Value,
}

impl StopReminder {
    /// 现行 Board 提交成功后的 stop 提醒（共享执行器既有默认值）。
    #[must_use]
    pub fn board_submit() -> Self {
        Self {
            category: ReminderCategory::Lifecycle,
            source: "board".into(),
            kind: "board_submit_stop".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            body: "Board result submitted; ending this run.".into(),
            summary: Some("Board result submitted".into()),
            metadata: serde_json::json!({"continue": false}),
        }
    }
}

impl Default for StopReminder {
    fn default() -> Self {
        Self::board_submit()
    }
}

impl ProtocolTools {
    /// Board worker 协议工具策略：只有 `BoardSubmit` 终止，并使用 Board stop 提醒。
    #[must_use]
    pub fn board_submit() -> Self {
        Self {
            terminating: TerminatingTools::Named(vec!["BoardSubmit".into()]),
            stop_reminder: StopReminder::board_submit(),
        }
    }
}

#[cfg(test)]
#[path = "profile_test.rs"]
mod tests;
