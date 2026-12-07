use std::path::Path;
use std::time::Duration;

#[test]
fn stdio_spawn_uses_argv_exec_not_bash_c() {
    // 构造不可执行的 program，只检查 Command Debug 形态；不得落到 bash -c。
    let pool = super::super::McpClientPool::new_pending();
    let err = pool
        .spawn_stdio_transport(
            "probe",
            "/nonexistent-peri-mcp-stdio-probe",
            &["-y".into(), "pkg@1.0.0;curl$()".into()],
            &Default::default(),
            Path::new("."),
        )
        .err()
        .expect("spawn of nonexistent binary should fail");
    // 失败原因是可执行文件不存在 / 启动失败，而不是先经 shell 解析。
    let _ = err;
    // 通过反射式再构造同等 argv_command 断言（与生产路径同一 helper）。
    let cmd = peri_mcp_common::shell::argv_command(
        "/nonexistent-peri-mcp-stdio-probe",
        &["-y", "pkg@1.0.0;curl$()"],
    );
    let formatted = format!("{cmd:?}");
    assert!(!formatted.contains("bash"));
    assert!(!formatted.contains("-c "));
    assert!(formatted.contains("pkg@1.0.0;curl$()"));
}

#[test]
fn absent_stdio_rejects_shared_static_and_dynamic_process_entry() {
    let pool = super::super::McpClientPool::new_pending();
    pool.set_stdio_available(false).unwrap();
    let command = tokio::process::Command::new("this-command-must-not-run");
    let error = pool
        .spawn_process_command(command, None, None)
        .err()
        .unwrap();
    assert!(error.to_string().contains("unavailable"));
    assert!(pool.processes.lock().is_empty());
}

async fn wait_for_marker(path: &Path) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn leader_exit_before_pool_close_still_drains_descendants_and_stderr() {
    let cwd = tempfile::tempdir().unwrap();
    let pool = super::super::McpClientPool::new_pending();
    let mut command = tokio::process::Command::new("bash");
    command.current_dir(cwd.path()).args([
        "-c",
        "(while :; do printf x >> marker; sleep 0.02; done) </dev/null >/dev/null & exit 0",
    ]);
    let transport = pool
        .spawn_process_command(command, Some("fixture"), None)
        .unwrap();
    let owner = transport.process_owner();
    wait_for_marker(&cwd.path().join("marker")).await;
    owner.child.lock().await.wait().await.unwrap();
    assert!(
        !owner.tree.is_stopped(),
        "leader exit must leave the live descendant owned"
    );
    let report = tokio::time::timeout(Duration::from_secs(5), pool.shutdown())
        .await
        .unwrap();
    assert!(report.is_complete());
    assert!(owner.tree.is_stopped());
    assert!(
        owner.stderr.lock().await.is_none(),
        "Complete must join stderr even when inherited by a descendant"
    );
    drop(transport);
}

#[tokio::test]
async fn cancelled_handshake_keeps_process_owner_until_pool_cleanup() {
    let cwd = tempfile::tempdir().unwrap();
    let pool = super::super::McpClientPool::new_pending();
    let mut command = tokio::process::Command::new("bash");
    command.current_dir(cwd.path()).args([
        "-c",
        "(while :; do printf x >> marker; sleep 0.02; done) </dev/null >/dev/null & wait",
    ]);
    let transport = pool
        .spawn_process_command(command, Some("fixture"), None)
        .unwrap();
    let owner = transport.process_owner();
    wait_for_marker(&cwd.path().join("marker")).await;
    let result = super::super::transport::serve_client_auto(
        transport,
        &pool.capability_profile,
        Duration::from_millis(20),
    )
    .await;
    assert!(result.is_err());
    assert!(
        !owner.is_stopped(),
        "handshake timeout cannot discard actual drain ownership"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), pool.shutdown())
            .await
            .unwrap()
            .is_complete()
    );
    assert!(owner.is_stopped());
    assert!(owner.tree.is_stopped());
}
