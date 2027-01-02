//! Asynchronous summaries and restoration of previously committed projections.

pub(crate) mod budget;
pub mod config;
pub(crate) mod generation;
pub(crate) mod handoff;
pub mod hard_memory;
pub mod projection;
pub mod recovery_refresh;
#[cfg(test)]
pub(crate) mod selection;
mod summary;

pub use config::{CompactConfig, CONTINUATION_HINT};
pub use hard_memory::{
    from_parts, is_hard_memory_content, snapshot_from_runtime, HardMemoryGoal, HardMemorySnapshot,
    HardMemorySource, HardMemoryTask, RecoveryInvocation, RecoveryRoute, RecoveryTools,
    RuntimeHardMemory, HARD_MEMORY_HEADER,
};
pub use peri_acp_types::compact::{
    extract_file_info, extract_skill_names, CompactOutcome, FullEscalationReason,
};
pub use projection::{
    plan_from_persisted_directives, render_llm_view, MessageProjectionDirective,
    PersistedDirectiveRestore, ProjectionAction, ProjectionActionEntry, ProjectionTarget,
    ProviderCapabilities, ProviderProtocol, RestoredProjectionDirectives, CORRUPTED_PROJECTION,
    DIRECTIVE_VERSION_MISMATCH, NO_PERSISTED_DIRECTIVES, PROJECTION_POLICY_VERSION,
};
pub use recovery_refresh::{
    has_hard_memory, refresh_recovery_memory, RecoveryRefreshReport, ADVANCED_SNAPSHOT_NOTE,
    STALE_RECOVERY_HINT_CORRECTION,
};

#[cfg(test)]
#[path = "projection_test.rs"]
mod projection_tests;

#[cfg(test)]
#[path = "projection_render_test.rs"]
mod projection_render_tests;

#[cfg(test)]
#[path = "projection_restore_test.rs"]
mod projection_restore_tests;

#[cfg(test)]
#[path = "projection_estimate_test.rs"]
mod projection_estimate_tests;

#[cfg(test)]
#[path = "projection_tool_use_test.rs"]
mod projection_tool_use_tests;

#[cfg(test)]
#[path = "hard_memory_test.rs"]
mod hard_memory_tests;
#[cfg(test)]
#[path = "projection_position_test.rs"]
mod projection_position_tests;
#[cfg(test)]
#[path = "prompt_contract_test.rs"]
mod prompt_contract_tests;

#[cfg(test)]
#[path = "generation_test.rs"]
mod generation_tests;
