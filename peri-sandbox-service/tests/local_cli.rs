//! Exercise the shipped CLI, its worker and the loopback MCP transport together.
//! Direct mode keeps this lifecycle test independent of host SRT provisioning.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use peri_sandbox::mcp::MCP_PROTOCOL_VERSION;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

const ID: &str = "sbx_0123456789abcdef0123456789abcdef";
const LIMIT: Duration = Duration::from_secs(45);

fn cli(home: &Path, action: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_peri-sandbox"));
    cmd.arg(action)
        .env("HOME", home)
        .env_remove("PERI_SANDBOX_SETTINGS")
        .env_remove("PERI_SANDBOX_PROVIDER")
        .env_remove("PERI_SWARM_SANDBOXES_ROOT")
        .kill_on_drop(true);
    cmd
}

async fn output(cmd: &mut Command) -> Output {
    timeout(LIMIT, cmd.output())
        .await
        .expect("CLI timed out")
        .unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn failure(output: &Output, expected: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["code"], expected, "{stderr}");
}

fn run(home: &Path) -> Command {
    let mut cmd = cli(home, "run");
    cmd.args(["--stdio", "--disabled-srt", "--min-free-bytes", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    cmd
}

struct Instance {
    child: Child,
    ready: Value,
}

impl Instance {
    async fn start(cmd: &mut Command) -> Self {
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let bytes = timeout(LIMIT, stdout.read_line(&mut line))
            .await
            .expect("no ready frame")
            .unwrap();
        assert!(bytes > 0, "CLI exited without a ready frame");
        let ready: Value = serde_json::from_str(&line).expect("invalid ready frame");
        assert!(ready["token"].as_str().is_some_and(|s| !s.is_empty()));
        Self { child, ready }
    }

    fn workspace(&self) -> PathBuf {
        PathBuf::from(self.ready["workspacePath"].as_str().unwrap())
    }

    async fn close(mut self) {
        drop(self.child.stdin.take());
        let status = timeout(LIMIT, self.child.wait())
            .await
            .expect("stdin EOF did not stop the CLI")
            .unwrap();
        assert!(status.success(), "CLI shutdown failed: {status}");
    }

    async fn read_marker(&self) {
        let url = self.ready["mcpUrl"].as_str().unwrap();
        assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/mcp"));
        let response = reqwest::Client::builder().no_proxy().timeout(LIMIT).build().unwrap()
            .post(url)
            .bearer_auth(self.ready["token"].as_str().unwrap())
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", MCP_PROTOCOL_VERSION)
            .header("mcp-method", "tools/call")
            .header("mcp-name", "Read")
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "Read", "arguments": {"file_path": "marker.txt"},
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": MCP_PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientInfo": {"name": "local-cli-test", "version": "1"},
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
        // The transport supports JSON and a single JSON-RPC result framed as SSE.
        let reply = response
            .lines()
            .find_map(|line| {
                let data = line.strip_prefix("data:").unwrap_or(line);
                serde_json::from_str::<Value>(data)
                    .ok()
                    .filter(|v| v["id"] == 1)
            })
            .expect("missing MCP result");
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|s| s.contains("local workspace marker")),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn close_preserves_workspace_and_delete_is_explicit_and_idempotent() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let instance = Instance::start(run(home).args(["--sandbox-id", ID])).await;
    assert_eq!(instance.ready["sandboxId"], ID);
    let workspace = instance.workspace();
    fs::write(workspace.join("marker.txt"), "local workspace marker").unwrap();
    failure(
        &output(cli(home, "delete").args(["--sandbox-id", ID])).await,
        "conflict",
    );
    instance.close().await;

    let reopened = Instance::start(run(home).args(["--sandbox-id", ID])).await;
    assert_eq!(reopened.workspace(), workspace);
    reopened.read_marker().await;
    reopened.close().await;
    for _ in 0..2 {
        success(&output(cli(home, "delete").args(["--sandbox-id", ID])).await);
        assert!(!workspace.exists());
    }
}

#[tokio::test]
async fn independent_ids_can_run_together_and_external_workspace_survives_delete() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let external = home.canonicalize().unwrap().join("caller owned");
    fs::create_dir(&external).unwrap();
    fs::set_permissions(&external, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(external.join("marker.txt"), "local workspace marker").unwrap();
    let first = Instance::start(
        run(home)
            .args(["--sandbox-id", ID, "--workspace"])
            .arg(&external),
    )
    .await;
    let second = Instance::start(run(home).args(["--session-key", "another"])).await;
    assert_eq!(
        second.ready["sandboxId"],
        peri_sandbox::derive_sandbox_id("another")
    );
    assert_eq!(first.workspace(), external);
    first.read_marker().await;
    first.close().await;
    success(&output(cli(home, "delete").args(["--sandbox-id", ID])).await);
    assert_eq!(
        fs::read_to_string(external.join("marker.txt")).unwrap(),
        "local workspace marker"
    );
    assert!(second.workspace().is_dir());
    second.close().await;
}

#[tokio::test]
async fn init_and_local_doctor_use_the_selected_settings_without_a_hosted_service() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = home.join("custom.json");
    let root = home.join("custom root");
    let init = output(
        cli(&home, "init")
            .arg("--settings")
            .arg(&settings)
            .arg("--sandboxes-root")
            .arg(&root),
    )
    .await;
    success(&init);
    let original = fs::read(&settings).unwrap();
    failure(
        &output(cli(&home, "init").arg("--settings").arg(&settings)).await,
        "conflict",
    );
    assert_eq!(fs::read(&settings).unwrap(), original);

    let doctor = output(
        cli(&home, "doctor")
            .args(["--local", "--disabled-srt", "--settings"])
            .arg(&settings),
    )
    .await;
    success(&doctor);
    let report: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(report["supported"], true);
    assert_eq!(report["provider"], "direct");
    assert_eq!(report["sandboxesRoot"], json!(root));

    // A settings file produced by the old CLI may still identify the retired
    // external worker. The local runtime must use its own executable.
    let mut old: Value = serde_json::from_slice(&original).unwrap();
    old["periPath"] = json!(home.join("retired-binary"));
    old["periSha256"] = json!("0".repeat(64));
    fs::write(&settings, old.to_string()).unwrap();
    let workspace = root.join(ID).join("workspace");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&workspace)
        .unwrap();
    fs::write(workspace.join("marker.txt"), "local workspace marker").unwrap();
    let instance = Instance::start(
        run(&home)
            .args(["--sandbox-id", ID, "--settings"])
            .arg(&settings),
    )
    .await;
    assert_eq!(instance.workspace(), workspace);
    instance.read_marker().await;
    instance.close().await;
}

#[tokio::test]
async fn invalid_options_and_unresolved_legacy_locks_do_not_remove_existing_work() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join(".peri-sandbox/sandboxes").join(ID);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    fs::write(dir.join(".lock"), r#"{"ownerPid":1}"#).unwrap();
    fs::write(dir.join("existing"), "keep").unwrap();
    failure(
        &output(cli(home, "delete").args(["--sandbox-id", ID])).await,
        "conflict",
    );
    failure(
        &output(cli(home, "delete").args(["--sandbox-id", "invalid"])).await,
        "invalid_options",
    );
    assert_eq!(fs::read_to_string(dir.join("existing")).unwrap(), "keep");
}

#[tokio::test]
async fn interactive_run_cleans_up_on_termination_and_allows_reopening() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let mut child = cli(home, "run")
        .args([
            "--disabled-srt",
            "--min-free-bytes",
            "0",
            "--sandbox-id",
            ID,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    timeout(LIMIT, stdout.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["id"], ID);
    assert!(ready.get("token").is_none());
    let path = PathBuf::from(ready["tokenFile"].as_str().unwrap());
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let pid = i32::try_from(child.id().unwrap()).unwrap();
    // SAFETY: this is our live, unreaped foreground child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    assert!(timeout(LIMIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert!(!path.exists());
    Instance::start(run(home).args(["--sandbox-id", ID]))
        .await
        .close()
        .await;
}

#[tokio::test]
async fn early_stdin_eof_releases_the_instance() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    success(&output(run(home).args(["--sandbox-id", ID]).stdin(Stdio::null())).await);
    Instance::start(run(home).args(["--sandbox-id", ID]))
        .await
        .close()
        .await;
}
