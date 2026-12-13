//! The launch mode sets the upper bound for every host, including cold reattachments.

use peri_acp::host::assemble::HostCapabilities;

/// Trusted deployment input. Never deserialize this from a session or agent request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeploymentCapabilityProfile {
    /// Single-operator Mini has the local sources of a standalone Peri host.
    MiniFull,
    /// Cluster keeps local capabilities closed even on a machine with local settings.
    ClusterClosed,
}

impl DeploymentCapabilityProfile {
    pub(super) fn host_capabilities(self) -> HostCapabilities {
        let local = match self {
            Self::MiniFull => true,
            Self::ClusterClosed => false,
        };
        HostCapabilities {
            builtin_mcp: local,
            stdio_mcp: local,
            cron: local,
            plugins: local,
            settings_hooks: local,
            // Kanban follows coordinator-v1. Skills follow the session assembly plan.
            closed_builtin: &[],
        }
    }

    /// Tick ownership follows the same deployment gate as the cron scheduler.
    pub fn drive_cron_tick(self) -> bool {
        self.host_capabilities().cron
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_matches_standalone_and_cluster_explicitly_closes_every_source() {
        let mini = DeploymentCapabilityProfile::MiniFull;
        assert_eq!(mini.host_capabilities(), HostCapabilities::default());
        assert!(mini.drive_cron_tick());
        let cluster = DeploymentCapabilityProfile::ClusterClosed;
        assert_eq!(
            cluster.host_capabilities(),
            HostCapabilities {
                builtin_mcp: false,
                stdio_mcp: false,
                cron: false,
                plugins: false,
                settings_hooks: false,
                closed_builtin: &[],
            }
        );
        assert!(!cluster.drive_cron_tick());
    }
}
