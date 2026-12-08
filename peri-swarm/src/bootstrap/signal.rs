//! Process shutdown signals shared by the Mini and Cluster entries.

use super::BootstrapError;

/// Resolve when the process is asked to stop: `SIGINT` (Ctrl-C) or `SIGTERM`.
pub(super) async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

/// Fold a failed signal wait into the entry's error channel.
pub(super) fn signal_error(error: std::io::Error) -> BootstrapError {
    BootstrapError::Signal(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::signal_error;
    use crate::bootstrap::BootstrapError;

    #[test]
    fn signal_error_keeps_the_io_message() {
        match signal_error(std::io::Error::other("signal handler unavailable")) {
            BootstrapError::Signal(reason) => {
                assert_eq!(reason, "signal handler unavailable");
            }
            other => panic!("expected a signal error, got {other:?}"),
        }
    }
}
