//! Exercise real local session admission, the builtin MCP connection and the SQLite
//! writer. Only the final SSH wire varies. An isolated child owns HOME and PATH,
//! so the harness never mutates another test's SSH profile or environment.
use crate::host::{
    requests::{execution, handle_request},
    AcpServerConfig, SharedSessions,
};
use crate::provider::LlmProvider;
use crate::transport::AcpTransport;
use peri_acp_types::ports::McpPoolPort;
use peri_acp_types::workspace_execution::ExecutionReceipt;
use serde_json::{json, Value};
use serial_test::serial;
use std::{collections::HashMap, fs, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Fixture {
    cfg: AcpServerConfig,
    sessions: SharedSessions,
    transport: Arc<dyn AcpTransport>,
    id: String,
    local: PathBuf,
    remote: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    async fn open() -> Self {
        Self::open_with_default(None).await
    }

    async fn open_with_default(default_target: Option<&str>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().canonicalize().unwrap().join("local");
        Self::open_at(temp, local, default_target).await
    }

    async fn open_at(
        temp: tempfile::TempDir,
        local: PathBuf,
        default_target: Option<&str>,
    ) -> Self {
        let root = temp.path().canonicalize().unwrap();
        let remote = root.join("remote");
        let start = "service 一";
        fs::create_dir(&local).unwrap();
        fs::create_dir_all(remote.join(start)).unwrap();
        fs::write(local.join("same.txt"), "local-original").unwrap();
        fs::write(remote.join(start).join("same.txt"), "remote-original").unwrap();
        fs::write(local.join("AGENTS.md"), "local policy").unwrap();
        fs::write(remote.join(start).join("AGENTS.md"), "remote policy").unwrap();
        // Only the Linux pipe tests run the remote Bash in this temporary
        // directory. SSH targets always use POSIX paths, even on Windows.
        let target_root = if cfg!(target_os = "linux") {
            remote.to_str().unwrap()
        } else {
            "/srv/test-builder"
        };
        // Global registration only. No endpoint can be supplied at switch time.
        let mut settings = json!({"execution":{"targets":{
            "build":{"host":"test-builder","root":target_root, "startDir":start},
            "missing":{"host":"test-builder","root":target_root, "startDir":"not-created"}
        }}});
        if let Some(id) = default_target {
            settings["execution"]["defaultTarget"] = json!(id);
        }
        fs::write(root.join("test_config.json"), settings.to_string()).unwrap();
        let config = super::make_peri_config_with_provider(super::make_provider_config(
            "test",
            "openai",
            "fixture-key",
            "fixture-model",
        ));
        let provider = LlmProvider::from_config(&config).unwrap();
        let mut cfg = super::make_server_config(config, provider, &temp).await;
        cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
            startup_cwd: local.to_str().unwrap().to_owned(),
            bare: true,
            drive_cron_tick: false,
            mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
            capabilities: Default::default(),
        });
        let transport: Arc<dyn AcpTransport> = Arc::new(super::MockTransport::default());
        let mut sessions = HashMap::new();
        let response = handle_request(
            "session/new",
            &json!({"cwd":local}),
            &cfg,
            &mut sessions,
            &transport,
        )
        .await
        .unwrap();
        let id = response["sessionId"].as_str().unwrap().to_owned();
        super::append_human_message(&cfg, &id, "history before HMR").await;
        Self {
            cfg,
            sessions: Arc::new(tokio::sync::Mutex::new(sessions)),
            id,
            transport,
            local,
            remote: remote.join(start),
            _temp: temp,
        }
    }

    async fn targets(&self) -> Value {
        execution::targets(&self.sessions.lock().await[&self.id]).unwrap()
    }

    fn request(&self, epoch: u64, target: &str) -> Value {
        json!({"sessionId": self.id, "workspaceEpoch":epoch, "targetId": target, "switchId":Uuid::new_v4().to_string()})
    }

    async fn switch(&self, params: Value) -> anyhow::Result<Value> {
        execution::switch(params, &self.sessions, CancellationToken::new()).await
    }

    async fn pool(&self) -> Arc<dyn McpPoolPort> {
        self.sessions.lock().await[&self.id]
            .environment
            .as_ref()
            .unwrap()
            .cfg
            .mcp_pool
            .as_ref()
            .unwrap()
            .clone()
    }

    async fn close(&self) {
        let mut sessions = self.sessions.lock().await;
        handle_request(
            "session/close",
            &json!({"sessionId": self.id}),
            &self.cfg,
            &mut sessions,
            &self.transport,
        )
        .await
        .unwrap();
        assert!(!sessions.contains_key(&self.id));
    }

    async fn receipt(&self) -> Option<ExecutionReceipt> {
        let meta = self
            .cfg
            .session_resources
            .load_session_meta(&self.id)
            .await
            .unwrap();
        ExecutionReceipt::read(meta.config.as_deref()).unwrap()
    }
}

#[tokio::test]
#[serial]
async fn local_target_preserves_the_admitted_git_root_and_nested_cwd() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap().join("repo");
    fs::create_dir(&repo).unwrap();
    let mut git = tokio::process::Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|key| key.starts_with("GIT_")) {
            git.env_remove(name);
        }
    }
    let init = git
        .current_dir(&repo)
        .args(["init", "--quiet"])
        .output()
        .await
        .unwrap();
    assert!(init.status.success(), "git init failed: {init:?}");

    let f = Fixture::open_at(temp, repo.join("src"), None).await;
    let view = f.targets().await;
    let local = view["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["targetId"] == "local")
        .unwrap();
    assert_eq!(local["root"], json!(repo.canonicalize().unwrap()));
    assert_eq!(local["startDir"], "src");
    assert_eq!(view["cwd"], json!(f.local));
    f.close().await;
}

#[tokio::test]
#[serial]
async fn target_subscription_and_busy_gate_do_not_enqueue_or_commit_a_switch() {
    let f = Fixture::open().await;
    let request = f.request(0, "build");
    let pool = f.pool().await;
    let slot = pool.workspace_slot().unwrap();
    assert!(slot.targets().is_empty());
    assert!(f.switch(request.clone()).await.is_err());
    let current = f.targets().await;
    assert_eq!(current["activeTarget"], "local");
    assert_eq!(current["cwd"], json!(f.local));
    assert_eq!(current["workspaceEpoch"], 0);
    let target = current["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["targetId"] == "build")
        .unwrap();
    assert_eq!(target["transport"], "ssh");
    assert!(target["root"].as_str().unwrap().starts_with('/'));
    assert_eq!(target["startDir"], "service 一");
    let lease = slot.try_acquire().unwrap();
    let failure = f.switch(request.clone()).await.unwrap_err();
    assert!(failure.to_string().contains("workspace_busy"), "{failure}");
    drop(lease);
    f.sessions
        .lock()
        .await
        .get_mut(&f.id)
        .unwrap()
        .continuation_armed = true;
    let failure = f.switch(request).await.unwrap_err();
    assert!(failure.to_string().contains("workspace_busy"), "{failure}");
    f.sessions
        .lock()
        .await
        .get_mut(&f.id)
        .unwrap()
        .continuation_armed = false;
    assert!(f
        .switch(f.request(1, "build"))
        .await
        .unwrap_err()
        .to_string()
        .contains("workspace_stale"));
    assert!(f.switch(f.request(0, "unregistered")).await.is_err());
    let mut invalid = f.request(0, "build");
    invalid["root"] = json!("/tmp");
    assert!(f.switch(invalid).await.is_err());
    assert_eq!(f.switch(f.request(0, "local")).await.unwrap(), current);
    assert!(f.receipt().await.is_none());
    assert_eq!(f.cfg.session_resources.mq_count(&f.id).await.unwrap(), 0);
    assert_eq!(f.targets().await, current);
    assert!(f.remote.join("same.txt").exists());
    f.close().await;
}

/// The second session has the same local workspace and SQLite store as the
/// first one. A known session ID alone cannot grant access to its targets.
#[tokio::test]
#[serial]
async fn workspace_requests_are_bound_to_the_initialized_mpsc_connection() {
    use std::time::Duration;
    let f = Fixture::open().await;
    let states = std::mem::take(&mut *f.sessions.lock().await);
    let other = states[&f.id].environment.clone().unwrap();
    let old_slot = other
        .cfg
        .mcp_pool
        .as_ref()
        .unwrap()
        .workspace_slot()
        .unwrap();
    let (client, server) = super::start_session_server_loop(f.cfg, states).await;

    let check = async {
        let targets = "_peri/workspace/targets";
        let switch = "_peri/workspace/switch";
        let created = client
            .send_request("session/new", json!({"cwd":f.local}))
            .await
            .unwrap();
        let active = created["sessionId"].as_str().unwrap();
        assert_ne!(active, f.id);
        let request = |id: &str| json!({"sessionId":id,"workspaceEpoch":0,"targetId":"local","switchId":Uuid::new_v4().to_string()});
        for (method, params) in [
            (targets, json!({"sessionId":f.id})),
            (switch, request(&f.id)),
        ] {
            let error = client.send_request(method, params).await.unwrap_err();
            assert_eq!(error.code, -32602);
        }
        assert!(old_slot.targets().is_empty());
        let params = json!({"sessionId":active});
        let listed = client.send_request(targets, params.clone()).await.unwrap();
        assert_eq!(listed["enabled"], true);
        assert_eq!(listed["activeTarget"], "local");
        assert_eq!(listed["workspaceEpoch"], 0);
        // An idempotent local selection reaches the switch handler without
        // touching any machine registered in the test profile.
        let acknowledged = client.send_request(switch, request(active)).await.unwrap();
        assert_eq!(listed, acknowledged);
        let mut stale = request(active);
        stale["workspaceEpoch"] = json!(9);
        let failure = client.send_request(switch, stale).await.unwrap_err();
        assert!(failure.message.contains("workspace_stale"), "{failure:?}");
        client
            .send_request("session/close", params.clone())
            .await
            .unwrap();
        let failure = client.send_request(targets, params).await.unwrap_err();
        assert_eq!(failure.code, -32602);
        assert!(old_slot.targets().is_empty());
    };
    tokio::time::timeout(Duration::from_secs(20), check)
        .await
        .expect("workspace requests must not block server dispatch");
    client.close();
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap();
    assert!(other.shutdown().await);
}

#[cfg(target_os = "linux")]
mod pipe {
    use super::*;
    use peri_acp_types::session::{MessageActivation, MessageKind, MessageSource};
    use peri_acp_types::store::PersistedPayload;
    use peri_acp_types::system_reminder::{ReminderAudience, ReminderDelivery};
    use peri_acp_types::workspace_execution::WorkspaceProposal;
    use std::{env, os::unix::fs::PermissionsExt, process::Command};

    async fn read(pool: &dyn McpPoolPort) -> String {
        pool.call_instance_tool("workspace", "Read", json!({"file_path":"same.txt"}), None)
            .await
            .unwrap()
    }

    async fn write(pool: &dyn McpPoolPort, content: &str) {
        pool.call_instance_tool(
            "workspace",
            "Write",
            json!({"file_path":"same.txt","content":content}),
            None,
        )
        .await
        .unwrap();
    }

    async fn round_trip() {
        let f = Fixture::open().await;
        let storage = &f.cfg.session_resources;
        let original = storage.load_session_binding(&f.id).await.unwrap();
        let pool = f.pool().await;
        let initial = f.targets().await;
        assert!(read(pool.as_ref()).await.contains("local-original"));
        let failure = f.switch(f.request(0, "missing")).await.unwrap_err();
        assert!(!failure.to_string().contains("workspace_busy"), "{failure}");
        assert_eq!(f.targets().await, initial);
        assert!(f.receipt().await.is_none());
        assert_eq!(storage.mq_count(&f.id).await.unwrap(), 0);

        let slot = pool.workspace_slot().unwrap();
        slot.publish_proposal(WorkspaceProposal {
            target_id: "build".into(),
            request_id: "one".into(),
        })
        .unwrap();
        assert_eq!(f.targets().await["proposal"]["requestId"], "one");
        let mut first = f.request(0, "build");
        first["requestId"] = json!("expired");
        assert!(f.switch(first.clone()).await.is_err());
        first["requestId"] = json!("one");
        let remote = f.switch(first.clone()).await.unwrap();
        assert_eq!(remote["activeTarget"], "build");
        assert_eq!(remote["workspaceEpoch"], 1);
        assert_eq!(remote["cwd"], json!(f.remote));
        assert!(remote["proposal"].is_null());
        assert_eq!(f.switch(first).await.unwrap(), remote);
        assert_eq!(storage.mq_count(&f.id).await.unwrap(), 1);
        assert_eq!(f.receipt().await.unwrap().epoch, 1);
        assert!(Arc::ptr_eq(&pool, &f.pool().await));
        assert_eq!(
            pool.refreshed_project_instructions(&f.id)
                .unwrap()
                .main
                .as_deref(),
            Some("remote policy")
        );
        assert!(read(pool.as_ref()).await.contains("remote-original"));
        write(pool.as_ref(), "remote-change").await;
        assert_eq!(
            fs::read_to_string(f.remote.join("same.txt")).unwrap(),
            "remote-change"
        );
        assert_eq!(
            fs::read_to_string(f.local.join("same.txt")).unwrap(),
            "local-original"
        );

        let local = f.switch(f.request(1, "local")).await.unwrap();
        assert_eq!(local["workspaceEpoch"], 2);
        assert_eq!(local["cwd"], json!(f.local));
        assert_eq!(
            pool.refreshed_project_instructions(&f.id)
                .unwrap()
                .main
                .as_deref()
                .map(str::trim),
            Some("local policy")
        );
        assert!(read(pool.as_ref()).await.contains("local-original"));
        write(pool.as_ref(), "local-change").await;
        assert_eq!(
            fs::read_to_string(f.local.join("same.txt")).unwrap(),
            "local-change"
        );
        let last = f.request(2, "build");
        let final_view = f.switch(last.clone()).await.unwrap();
        assert_eq!(final_view["workspaceEpoch"], 3);
        assert!(read(pool.as_ref()).await.contains("remote-change"));
        assert!(f.switch(f.request(1, "local")).await.is_err());
        assert_eq!(storage.load_session_binding(&f.id).await.unwrap(), original);
        let notices = storage.mq_query(&f.id, Default::default()).await.unwrap();
        assert_eq!(notices.len(), 3);
        for (i, entry) in notices.iter().enumerate() {
            let PersistedPayload::SystemReminder { reminder, .. } = &entry.payload else {
                panic!("expected a workspace notification")
            };
            assert_eq!(entry.policy.activation, MessageActivation::Passive);
            assert!(entry.policy.model_visible);
            assert_eq!(entry.kind, MessageKind::Info);
            assert_eq!(entry.source, MessageSource::SystemInjected);
            let r = reminder.as_reminder();
            assert_eq!(r.kind, "workspace_changed");
            assert_eq!(r.delivery, ReminderDelivery::Required);
            assert!(r.audiences.contains(ReminderAudience::Model));
            assert!(r.audiences.contains(ReminderAudience::Tui));
            assert_eq!(r.metadata["workspaceEpoch"], i + 1);
            assert_eq!(r.metadata["targetId"], ["build", "local", "build"][i]);
        }
        let saved = f.receipt().await.unwrap();
        assert_eq!(saved.epoch, 3);
        assert_eq!(saved.target_id, "build");
        assert_eq!(
            saved.switch_id.to_string(),
            last["switchId"].as_str().unwrap()
        );
        drop(pool);
        f.close().await;
        {
            let mut sessions = f.sessions.lock().await;
            handle_request(
                "session/resume",
                &json!({"sessionId": f.id,"cwd": f.local,"replayFrom":{"type":"start"}}),
                &f.cfg,
                &mut sessions,
                &f.transport,
            )
            .await
            .unwrap();
            let state = &sessions[&f.id];
            assert_eq!(state.session_id, f.id);
            assert_eq!(state.cwd, f.local.to_str().unwrap());
            assert_eq!(
                state.effective_messages()[0].content(),
                "history before HMR"
            );
        }
        assert_eq!(f.targets().await, final_view);
        assert_eq!(storage.load_session_binding(&f.id).await.unwrap(), original);
        assert_eq!(f.receipt().await.unwrap(), saved);
        assert!(read(f.pool().await.as_ref())
            .await
            .contains("remote-change"));
        assert_eq!(f.switch(last).await.unwrap(), final_view);
        assert_eq!(storage.mq_count(&f.id).await.unwrap(), 3);
        f.close().await;
    }

    async fn explicit_ssh_default_can_return_to_the_local_owner() {
        let f = Fixture::open_with_default(Some("build")).await;
        let storage = &f.cfg.session_resources;
        let original = storage.load_session_binding(&f.id).await.unwrap();
        let initial = f.targets().await;
        assert_eq!(initial["activeTarget"], "build");
        assert_eq!(initial["workspaceEpoch"], 0);
        assert_eq!(initial["cwd"], json!(f.remote));
        assert_eq!(
            f.sessions.lock().await[&f.id].cwd,
            f.local.to_str().unwrap()
        );
        let saved = f.receipt().await.unwrap();
        assert_eq!((saved.target_id.as_str(), saved.epoch), ("build", 0));
        assert_eq!(storage.mq_count(&f.id).await.unwrap(), 0);
        let pool = f.pool().await;
        assert!(read(pool.as_ref()).await.contains("remote-original"));
        let local = f.switch(f.request(0, "local")).await.unwrap();
        assert_eq!(local["activeTarget"], "local");
        assert_eq!(local["cwd"], json!(f.local));
        assert_eq!(local["workspaceEpoch"], 1);
        assert!(read(pool.as_ref()).await.contains("local-original"));
        assert_eq!(storage.load_session_binding(&f.id).await.unwrap(), original);
        assert_eq!(storage.mq_count(&f.id).await.unwrap(), 1);
        f.close().await;
    }

    const CHILD: &str = "PERI_TEST_WORKSPACE_PIPE";

    fn run_isolated(name: &str, openssh: bool) {
        if env::var(CHILD).as_deref() == Ok(name) {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    round_trip().await;
                    explicit_ssh_default_can_return_to_the_local_owner().await;
                });
            fs::write(
                PathBuf::from(env::var_os("HOME").unwrap()).join("passed"),
                "ok",
            )
            .unwrap();
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let base = home.to_str().unwrap();
        assert!(base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b)));
        let profile = home.join(".ssh");
        fs::create_dir(&profile).unwrap();
        let wrapper = home.join("ssh");
        if openssh {
            let user =
                String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
            let login = user.trim();
            assert_ne!(login, "root", "run this test as a non-root login");
            for key in ["host", "client"] {
                assert!(Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(home.join(key))
                    .status()
                    .unwrap()
                    .success());
            }
            fs::write(
                profile.join("known_hosts"),
                format!(
                    "fixture.invalid {}",
                    fs::read_to_string(home.join("host.pub")).unwrap()
                ),
            )
            .unwrap();
            fs::write(profile.join("config"),format!("Host test-builder\n HostName fixture.invalid\n User {login}\n IdentityFile \"{base}/client\"\n IdentitiesOnly yes\n")).unwrap();
            fs::write(home.join("sshd.conf"),format!("HostKey {base}/host\nAuthorizedKeysFile {base}/client.pub\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nPermitRootLogin no\nUsePAM no\nAllowUsers {login}\nDisableForwarding yes\nPermitTTY no\nPidFile {base}/sshd.pid\n")).unwrap();
            fs::write(&wrapper,format!("#!/bin/sh\nexec /usr/bin/ssh -o IdentityAgent=none -o 'ProxyCommand=/usr/sbin/sshd -i -f {base}/sshd.conf' \"$@\"\n")).unwrap();
        } else {
            // No daemon in routine CI. Preserve the real stdin/stdout process
            // boundary and run exactly the same Bash probes and tool scripts.
            fs::write(
                profile.join("config"),
                "Host test-builder\n HostName fixture.invalid\n User fixture\n",
            )
            .unwrap();
            fs::write(profile.join("known_hosts"), "fixture.invalid placeholder\n").unwrap();
            fs::write(
                &wrapper,
                "#!/bin/sh\nexec /bin/bash --noprofile --norc -p -s\n",
            )
            .unwrap();
        }
        fs::set_permissions(wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        let path = env::var_os("PATH").unwrap();
        let paths = std::iter::once(home.clone()).chain(env::split_paths(&path));
        let module = module_path!().split_once("::").unwrap().1;
        let status = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "--include-ignored",
                "--nocapture",
                &format!("{module}::{name}"),
            ])
            .env("HOME", &home)
            .env("PATH", env::join_paths(paths).unwrap())
            .env(CHILD, name)
            .env_remove("SSH_AUTH_SOCK")
            .status()
            .unwrap();
        assert!(status.success() && home.join("passed").is_file());
    }

    #[test]
    fn workspace_hmr_round_trip_over_private_bash_pipe() {
        run_isolated("workspace_hmr_round_trip_over_private_bash_pipe", false);
    }

    #[test]
    #[ignore = "needs OpenSSH sshd and a non-root login, no TCP listener"]
    fn workspace_hmr_round_trip_over_real_openssh() {
        run_isolated("workspace_hmr_round_trip_over_real_openssh", true);
    }
}
