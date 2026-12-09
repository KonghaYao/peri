use std::path::Path;

use super::*;

#[test]
fn worker_argv_matches_the_bun_provider_shape() {
    let args = worker_args(Path::new("/tmp/ws"));
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        rendered,
        [
            "mcp-start",
            "peri",
            "--capability",
            "workspace",
            "--stdio",
            "--confine-to-workspace",
            "--workspace",
            "/tmp/ws",
        ]
    );
}

#[test]
fn worker_args_keep_non_utf8_workspace_paths() {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let workspace = std::path::PathBuf::from(OsString::from_vec(b"/tmp/ws-\xff".to_vec()));
        let args = worker_args(&workspace);
        assert_eq!(args.len(), 8);
        assert_eq!(args[7], workspace.as_os_str());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_a_local_handshake_settles_the_worker_without_waiting_for_start_timeout() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let program = tmp.path().join("waiting-worker");
    std::fs::write(&program, "#!/bin/sh\ntouch started\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launcher = ProcessLauncher::direct_with_executable(
        program,
        Duration::from_secs(45),
        Duration::from_secs(2),
    );
    let workspace = tmp.path().join("instance/workspace");
    let spec = WorkerSpec {
        sandbox_id: "sbx_11111111111111111111111111111111".into(),
        run_id: "run_local".into(),
        workspace_path: workspace.clone(),
    };
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        let request_stop = async {
            while !workspace.join("started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel.cancel();
        };
        tokio::join!(
            launcher.start_local(spec, workspace.clone(), None, cancel.clone()),
            request_stop
        )
        .0
    })
    .await
    .expect("worker launch ignored cancellation");
    let error = result.unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::StartFailed);
    assert!(error.message().contains("cancelled"));
}

#[cfg(unix)]
#[tokio::test]
async fn launch_failure_includes_exit_status_and_stderr_tail() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let program = tmp.path().join("failing-worker");
    std::fs::write(
        &program,
        "#!/bin/sh\n\
         echo \"bwrap: Can't open source /: Function not implemented\" >&2\n\
         echo \"second line\" >&2\n\
         exit 7\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launcher = ProcessLauncher::direct_with_executable(
        program,
        Duration::from_secs(45),
        Duration::from_secs(2),
    );
    let workspace = tmp.path().join("instance/workspace");
    let spec = WorkerSpec {
        sandbox_id: "sbx_22222222222222222222222222222222".into(),
        run_id: "run_local".into(),
        workspace_path: workspace.clone(),
    };
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        launcher.start_local(spec, workspace, None, CancellationToken::new()),
    )
    .await
    .expect("worker launch did not fail fast");
    let error = result.unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::BackendExited);
    let message = error.message();
    assert!(message.contains("worker exit status: 7"), "{message}");
    assert!(message.contains("bwrap: Can't open source /"), "{message}");
    assert!(message.contains("second line"), "{message}");
}
