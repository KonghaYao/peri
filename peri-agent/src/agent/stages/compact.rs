//! Compact schedules at most one immutable summary per session. Only a request
//! that cannot currently fit yields its Loop to the Runtime.

mod compact_stage;
pub(crate) mod pending;
pub(super) mod runtime;

pub use compact_stage::run_compact;
pub(crate) use compact_stage::{admit_final_request, run_compact_core};
pub use pending::PendingCompact;

/// 调度异步压缩的触发来源，仅用于可观测日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompactReason {
    Proportional,
    Over,
    Resident,
}

impl CompactReason {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Proportional => "proportional",
            Self::Over => "over",
            Self::Resident => "resident",
        }
    }
}

#[path = "context_pressure.rs"]
pub(super) mod context_pressure;

#[cfg(test)]
#[path = "compact_retry_test.rs"]
mod tests;

#[cfg(test)]
#[path = "compact_scheduled_test.rs"]
mod compact_scheduled_tests;
