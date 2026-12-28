//! OS subprocess ownership shared by shell, MCP and JavaScript transports.
//! A termination request is not completion; owners must wait for actual group/job exit.
//! Unix commands start in a new session without an inherited controlling terminal.
//! Stdio descriptors remain the caller's responsibility; session isolation is not FD isolation.
//! Unix descendants that deliberately leave the group are outside this ownership boundary.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::process::{Child, Command};

#[cfg(unix)]
mod broker;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows_job;
#[cfg(windows)]
use windows_job as windows;

mod process_tree;
pub use process_tree::run_output;
#[cfg(unix)]
pub use process_tree::run_output_blocking;
pub use process_tree::ProcessTree;

/// Skip unattended Git probes only when macOS would launch the developer tools installer.
/// Match the child process's working directory for relative PATH entries.
#[cfg(target_os = "macos")]
pub async fn git_would_prompt(cwd: Option<&std::path::Path>) -> bool {
    let select = Command::new("/usr/bin/xcode-select");
    let mut which = Command::new("/usr/bin/which");
    if let Some(cwd) = cwd {
        which.current_dir(cwd);
    }
    let check = apple_git_needs_install(select, which);
    matches!(
        peri_time::timeout(std::time::Duration::from_millis(500), check).await,
        Ok(true)
    )
}

#[cfg(any(target_os = "macos", all(test, unix)))]
async fn apple_git_needs_install(mut select: Command, mut which: Command) -> bool {
    use std::process::Stdio;

    // Only probe PATH if xcode-select reports no active developer directory.
    // An independent Git earlier in PATH remains usable without Apple's tools.
    select.arg("-p").stdin(Stdio::null()).kill_on_drop(true);
    let Ok(selection) = run_output(select).await else {
        return false;
    };
    if selection.status.code() != Some(2) {
        return false;
    }
    which.arg("git").stdin(Stdio::null()).kill_on_drop(true);
    run_output(which)
        .await
        .is_ok_and(|found| found.status.success() && found.stdout == b"/usr/bin/git\n")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn only_unconfigured_apple_git_prompts_for_install() {
        fn stub(script: &str) -> Command {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script, "probe"]);
            command
        }
        for (select, which, expected) in [
            ("exit 2", "echo /usr/bin/git", true),
            ("exit 0", "echo /usr/bin/git", false),
            ("exit 1", "echo /usr/bin/git", false),
            ("exit 2", "echo /opt/homebrew/bin/git", false),
            ("exit 2", "exit 1", false),
        ] {
            assert_eq!(
                apple_git_needs_install(stub(select), stub(which)).await,
                expected,
                "{select}, {which}"
            );
        }
    }

    #[tokio::test]
    async fn leader_exit_does_not_settle_redirected_descendants() {
        let cwd = tempfile::tempdir().unwrap();
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                "sleep 60 >/dev/null 2>&1 & printf '%s' $! > descendant",
            ])
            .current_dir(cwd.path());
        let mut tree = ProcessTree::try_new().unwrap();
        tree.prepare(&mut command);
        let mut child = command.spawn().unwrap();
        tree.attach(&child).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert!(cwd.path().join("descendant").is_file());
        assert!(!tree.is_stopped());
        assert!(
            peri_time::timeout(Duration::from_millis(20), tree.wait_for_exit())
                .await
                .is_err()
        );
        tree.terminate();
        peri_time::timeout(Duration::from_secs(5), tree.wait_for_exit())
            .await
            .unwrap();
        assert!(tree.is_stopped());
        tree.terminate();
        assert!(tree.is_stopped());
    }

    #[tokio::test]
    async fn cancelled_exit_wait_preserves_owner_for_retry() {
        let mut command = Command::new("sleep");
        command.arg("60");
        let mut tree = ProcessTree::try_new().unwrap();
        tree.prepare(&mut command);
        let mut child = command.spawn().unwrap();
        tree.attach(&child).unwrap();
        assert!(
            peri_time::timeout(Duration::from_millis(20), tree.wait_for_exit())
                .await
                .is_err()
        );
        assert!(!tree.is_stopped());
        tree.terminate();
        child.wait().await.unwrap();
        peri_time::timeout(Duration::from_secs(5), tree.wait_for_exit())
            .await
            .unwrap();
    }
}
