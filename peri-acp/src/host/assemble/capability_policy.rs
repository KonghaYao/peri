//! Deployment restrictions are additive. A session or a new host can narrow them.

use std::collections::HashSet;

use peri_acp_types::builtin_mcp::{capability, BUILTIN_V5_CAPABILITIES};

use super::HostCapabilities;
use crate::session::executor::FrozenSessionData;
use crate::transport::types::AcpError;

impl HostCapabilities {
    /// Reject typos even when a broader gate already disables all builtins.
    pub fn validate(self) -> Result<(), AcpError> {
        for &name in self.closed_builtin {
            if capability(name).is_none() {
                return Err(AcpError::new(
                    -32602,
                    format!("Unknown builtin capability in deployment configuration: {name:?}"),
                ));
            }
        }
        Ok(())
    }

    /// Bare sessions have only workspace. Reopening one cannot add local integrations.
    pub(crate) fn session_closures(self, bare: bool) -> HashSet<String> {
        if !bare {
            return self.frozen_closures();
        }
        let mut closed = Self {
            stdio_mcp: false,
            plugins: false,
            settings_hooks: false,
            ..self
        }
        .frozen_closures();
        closed.extend(
            BUILTIN_V5_CAPABILITIES
                .iter()
                .filter(|item| item.name != "workspace")
                .map(|item| item.name.to_owned()),
        );
        closed
    }

    /// Leave the persisted snapshot and its prompt untouched. Merge the current host's
    /// restrictions into the in-memory chain used by the root and its subagents, then
    /// re-judge `coordinator-v1` against the current configuration.
    ///
    /// Deployment closures are merged before the beta policy replays and are never
    /// removed by it, so a live flag flip cannot reopen a capability this deployment
    /// closed.
    pub(crate) fn reconcile_frozen(
        self,
        frozen: FrozenSessionData,
        bare: bool,
        remote: bool,
        live: &peri_acp_types::beta_flags::BetaFlags,
        current_explicit_closed: &HashSet<String>,
    ) -> FrozenSessionData {
        let mut closed = self.session_closures(bare);
        if remote {
            closed.insert(crate::session::KANBAN_CAPABILITY.to_string());
        }
        crate::session::apply_live_coordinator_flag(frozen, live, &closed, current_explicit_closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peri_acp_types::builtin_mcp::closed_capability_names;

    #[test]
    fn deployment_builtin_names_are_validated_before_wider_gates_apply() {
        for builtin_mcp in [true, false] {
            let caps = HostCapabilities {
                builtin_mcp,
                closed_builtin: &["workspace", "workpace"],
                ..HostCapabilities::default()
            };
            let error = caps.validate().unwrap_err();
            assert_eq!(error.code, -32602);
            assert!(error.message.contains("workpace"));
        }
    }

    #[test]
    fn builtin_closures_narrow_the_scheduler_and_include_dependencies() {
        let caps = HostCapabilities {
            closed_builtin: &["workspace", "cron", "cron"],
            ..HostCapabilities::default()
        };
        caps.validate().unwrap();
        let disabled = caps.session_closures(false);
        let effective = caps.limit_session_sources(&disabled);
        assert!(!effective.cron);
        assert!(effective.builtin_mcp);
        let closed = closed_capability_names(disabled.iter().map(String::as_str));
        assert_eq!(
            closed,
            ["workspace", "kanban", "cron"].into_iter().collect()
        );
        let all = HostCapabilities {
            builtin_mcp: false,
            ..caps
        };
        let disabled = all.session_closures(false);
        assert!(!all.limit_session_sources(&disabled).cron);
        assert!(BUILTIN_V5_CAPABILITIES
            .iter()
            .all(|item| disabled.contains(item.name)));
    }

    #[test]
    fn bare_only_preserves_workspace_if_the_deployment_allows_it() {
        let full = HostCapabilities::default();
        for caps in [
            full,
            HostCapabilities {
                closed_builtin: &["workspace"],
                ..full
            },
        ] {
            let disabled = caps.session_closures(true);
            assert!(BUILTIN_V5_CAPABILITIES
                .iter()
                .filter(|item| item.name != "workspace")
                .all(|item| disabled.contains(item.name)));
            let restored = full.limit_session_sources(&disabled);
            assert_eq!(restored.builtin_mcp, caps.closed_builtin.is_empty());
            assert!(
                !restored.cron
                    && !restored.plugins
                    && !restored.stdio_mcp
                    && !restored.settings_hooks
            );
        }
    }
}
