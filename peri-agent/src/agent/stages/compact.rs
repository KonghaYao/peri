//! Compact schedules at most one immutable summary per session. Only a request
//! that cannot currently fit yields its Loop to the Runtime.

mod compact_stage;
pub(crate) mod pending;
pub(super) mod runtime;

pub use compact_stage::run_compact;
pub(crate) use compact_stage::{guard_final_request, run_compact_core};
pub use pending::PendingCompact;

#[path = "context_pressure.rs"]
pub(super) mod context_pressure;

#[cfg(test)]
#[path = "compact_retry_test.rs"]
mod tests;

#[cfg(test)]
#[path = "compact_scheduled_test.rs"]
mod compact_scheduled_tests;
