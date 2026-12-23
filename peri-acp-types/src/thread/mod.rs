//! Thread 元数据契约类型（自 peri-agent/src/thread 下沉，接口契约归 peri-acp-types）。
//!
//! 纯数据 + 强类型枚举，供 ThreadStore 契约（`crate::store`）与各层引用。
//! peri-agent::thread 保留 re-export 兼容路径。

/// Archived project workers carry a host-owned title and cannot be resumed as ordinary agents.
#[must_use]
pub fn is_retired_worker_title(title: &str) -> bool {
    title.starts_with("workflow:board:")
}

mod completion_target;
mod types;
pub use completion_target::{completion_target, with_completion_target, CompletionTargetError};

pub use types::{
    AgentStatus, CancelPolicy, ThreadId, ThreadListEntry, ThreadMeta, ThreadMetaParseError,
    WorkState,
};
