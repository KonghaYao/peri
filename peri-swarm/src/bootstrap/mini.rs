//! Single-process Swarm hosting through the same API and ACP service.
//!
//! Mini differs from Cluster only in the assembly it contributes; the process
//! order lives in [`super::launch`].

use super::launch::{self, LaunchEnv, LaunchMode};
use super::{BootstrapConfig, BootstrapError};

pub async fn run_mini(config: BootstrapConfig) -> Result<(), BootstrapError> {
    launch::run_process(config, LaunchMode::Mini, LaunchEnv::plain()).await
}
