//! Exercise the MCP boundary using one live connection and unrelated host and
//! target directories. Test execution has no need for sshd or HTTP.
use super::{
    connect, CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, Duration,
    GetTaskParams, WorkspaceMcpServer,
};
use peri_acp_types::workspace_execution::{
    BashRequest, BashTransport, ExecEvent, ExecStream, WorkspaceRuntime, WorkspaceSlot,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

struct Target(PathBuf);

#[async_trait::async_trait]
impl BashTransport for Target {
    async fn exec(&self, request: BashRequest, _: CancellationToken) -> anyhow::Result<ExecStream> {
        let output = tokio::process::Command::new("bash")
            .args(["-c", &request.script])
            .current_dir(&self.0)
            .kill_on_drop(true)
            .output()
            .await?;
        Ok(Box::pin(futures::stream::iter([
            Ok(ExecEvent::Stdout(output.stdout)),
            Ok(ExecEvent::Stderr(output.stderr)),
            Ok(ExecEvent::Exit(output.status.code().unwrap_or(1))),
        ])))
    }
}

fn remote(root: &Path) -> WorkspaceRuntime {
    WorkspaceRuntime {
        epoch: 1,
        target_id: "remote".into(),
        root: root.to_string_lossy().into_owned(),
        cwd: root.to_string_lossy().into_owned(),
        transport: Some(Arc::new(Target(root.to_owned()))),
        ..Default::default()
    }
}

type Client = rmcp::service::RunningService<rmcp::service::RoleClient, ClientConfig>;

async fn call(client: &Client, name: &'static str, args: Value, success: bool) -> String {
    let req = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let CallToolResponse::Complete(result) = client.peer().call_tool_once(req).await.unwrap()
    else {
        panic!("expected immediate result")
    };
    let text = result
        .content
        .iter()
        .filter_map(|b| b.as_text())
        .map(|t| t.text.as_str())
        .collect::<String>();
    assert_eq!(
        result.is_error == Some(true),
        !success,
        "{name} result {text}"
    );
    text
}

#[tokio::test]
async fn switches_without_reconnecting_or_falling_back() {
    let host = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    fs::write(host.path().join("one.txt"), "host").unwrap();
    fs::write(target.path().join("one.txt"), "remote").unwrap();
    fs::write(host.path().join("missing"), "private").unwrap();
    std::os::unix::fs::symlink(host.path(), target.path().join("escape")).unwrap();

    use peri_acp_types::workspace_resources::INSTRUCTION_MAIN_URI;
    use rmcp::model::{ReadResourceRequestParams, ResourceContents};
    fs::write(host.path().join("AGENTS.md"), "host instructions").unwrap();
    fs::write(target.path().join("AGENTS.md"), "target instructions").unwrap();
    let slot = WorkspaceSlot::default();
    let server = WorkspaceMcpServer::standalone(host.path().to_string_lossy())
        .with_resources(crate::WorkspaceResourcesInput::new())
        .with_workspace_slot(Some(slot.clone()));
    let (client, server_task) = connect(server.clone(), ClientCapabilities::default()).await;
    let read = json!({"file_path":"one.txt"});
    assert!(call(&client, "Read", read.clone(), true)
        .await
        .contains("host"));
    let mut next = remote(target.path());
    next.instructions = Some(Arc::new(crate::remote_instructions(&next).await.unwrap()));
    let mut switching = slot.try_switch(0).unwrap();
    // Host re-checks idle status while owning the publication lock.
    call(
        &client,
        crate::shell_tasks::SHELL_TASK_LIST_TOOL,
        json!({}),
        true,
    )
    .await;
    *switching = next;
    drop(switching);
    let main = client
        .peer()
        .read_resource(ReadResourceRequestParams::new(INSTRUCTION_MAIN_URI))
        .await
        .unwrap();
    let ResourceContents::TextResourceContents { text, .. } = &main.contents[0] else {
        panic!("missing main")
    };
    assert_eq!(text, "target instructions");
    assert!(call(&client, "Read", read.clone(), true)
        .await
        .contains("remote"));
    call(&client, "Read", json!({"file_path":"missing"}), false).await;
    call(
        &client,
        "Read",
        json!({"file_path":"escape/one.txt"}),
        false,
    )
    .await;
    if std::process::Command::new("rg")
        .arg("--version")
        .output()
        .is_ok()
    {
        assert!(call(
            &client,
            "Grep",
            json!({"pattern":"REMOTE","-i":true,"head_limit":0}),
            true
        )
        .await
        .contains("one.txt"));
    }
    // This fixture runs the target program on the test host. Successful
    // writes require Linux flock, chmod --reference and mv -T.
    #[cfg(target_os = "linux")]
    {
        let literal = "' $(touch injected) & $PATH";
        call(
            &client,
            "Edit",
            json!({"file_path":"one.txt","old_string":"remote","new_string":literal}),
            true,
        )
        .await;
        assert!(
            call(&client, "Bash", json!({"command":"cat one.txt"}), true)
                .await
                .contains(literal)
        );
        call(
            &client,
            "Write",
            json!({"file_path":"a'b.txt","content":literal}),
            true,
        )
        .await;
        assert!(call(&client, "Glob", json!({"pattern":"*.txt"}), true)
            .await
            .contains("a'b.txt"));
        assert_eq!(
            fs::read_to_string(target.path().join("a'b.txt")).unwrap(),
            literal
        );
        assert!(!target.path().join("injected").exists());
        assert!(!host.path().join("a'b.txt").exists());
    }
    *slot.try_switch(1).unwrap() = WorkspaceRuntime {
        epoch: 2,
        ..Default::default()
    };
    assert!(call(&client, "Read", read, true).await.contains("host"));
    drop(client);
    server_task.await.unwrap();
    server.shutdown_shell_tasks().await;
}

#[tokio::test]
async fn promotion_pins_target_and_launches_only_once() {
    let host = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let slot = WorkspaceSlot::new(remote(target.path()), vec![]);
    let server = WorkspaceMcpServer::standalone(host.path().to_string_lossy())
        .with_workspace_slot(Some(slot.clone()));
    let (client, server_task) = connect(
        server.clone(),
        ClientCapabilities::builder().enable_tasks().build(),
    )
    .await;
    let req = CallToolRequestParams::new("Bash").with_arguments(
        json!({"command":"printf x >> counter; sleep 0.3","timeout":2})
            .as_object()
            .unwrap()
            .clone(),
    );
    let CallToolResponse::Task(created) = client.peer().call_tool_once(req).await.unwrap() else {
        panic!("expected promoted task")
    };
    assert!(slot.try_switch(1).is_err());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let task = client
                .peer()
                .get_task(GetTaskParams::new(&created.task.task_id))
                .await
                .unwrap();
            if task.task.status().is_terminal() && slot.try_switch(1).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(target.path().join("counter")).unwrap(),
        "x"
    );
    assert!(!host.path().join("counter").exists());
    drop(client);
    server_task.await.unwrap();
    server.shutdown_shell_tasks().await;
}

#[tokio::test]
async fn instruction_probe_distinguishes_absence_from_read_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = remote(dir.path());
    assert!(crate::remote_instructions(&runtime)
        .await
        .unwrap()
        .main
        .is_none());
    fs::write(dir.path().join("AGENTS.md"), "target\n").unwrap();
    assert_eq!(
        crate::remote_instructions(&runtime)
            .await
            .unwrap()
            .main
            .as_deref(),
        Some("target\n")
    );
    fs::write(dir.path().join("CLAUDE.md"), "<!-- @import policy.md -->").unwrap();
    fs::write(dir.path().join("policy.md"), "imported").unwrap();
    let policy =
        crate::WorkspaceResourcesInput::new().with_instruction_excludes(vec!["*/AGENTS.md".into()]);
    assert_eq!(
        crate::remote_instructions_with_policy(&runtime, &policy)
            .await
            .unwrap()
            .main
            .as_deref(),
        Some("imported")
    );
    struct Broken(Target);
    #[async_trait::async_trait]
    impl BashTransport for Broken {
        async fn exec(
            &self,
            mut request: BashRequest,
            cancel: CancellationToken,
        ) -> anyhow::Result<ExecStream> {
            request.script.insert_str(0, "head(){ return 1; }\n");
            self.0.exec(request, cancel).await
        }
    }
    runtime.transport = Some(Arc::new(Broken(Target(dir.path().to_owned()))));
    assert!(crate::remote_instructions(&runtime).await.is_err());
}

// Rewind first performs a real GNU/Linux write on the emulated target.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn remote_rewind_and_output_refs_are_bound_to_one_epoch() {
    use rmcp::model::{
        ClientRequest, CustomRequest, MetaObject, ReadResourceRequestParams, RequestMetaObject,
        ResourceContents, ServerResult,
    };
    let host = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let slot = WorkspaceSlot::new(remote(target.path()), vec![]);
    let server = WorkspaceMcpServer::standalone(host.path().to_string_lossy())
        .with_workspace_slot(Some(slot.clone()));
    let (client, server_task) = connect(server.clone(), ClientCapabilities::default()).await;
    let mut req = CallToolRequestParams::new("Write").with_arguments(
        json!({"file_path":"note", "content":"new"})
            .as_object()
            .unwrap()
            .clone(),
    );
    req.meta=Some(RequestMetaObject(MetaObject(
        json!({(peri_mcp_common::invocation::INVOCATION_META_KEY):{"version":2,"toolCallId":"write-1"}})
            .as_object().unwrap().clone()
    )));
    client.peer().call_tool_once(req).await.unwrap();
    let path = target.path().join("note");
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    let rewind = || {
        ClientRequest::CustomRequest(CustomRequest::new(
            "workspace/rewindFiles",
            Some(
                json!({"changes":[{"kind":"write","path":"note","content":"new","tool_call_id":"write-1"}]}),
            ),
        ))
    };
    fs::write(&path, "user").unwrap();
    assert!(client.peer().send_request(rewind()).await.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "user");
    fs::write(&path, "new").unwrap();
    client.peer().send_request(rewind()).await.unwrap();
    assert!(!path.exists());
    let result = client
        .peer()
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            peri_acp_types::workspace_output::STORE_OUTPUT_METHOD,
            Some(json!({"content":"target data"})),
        )))
        .await
        .unwrap();
    let ServerResult::CustomResult(output) = result else {
        panic!("missing stored output")
    };
    let uri = output.0["uri"].as_str().unwrap();
    let path = Path::new(output.0["path"].as_str().unwrap());
    assert!(path.starts_with(target.path()));
    assert_eq!(fs::read_to_string(path).unwrap(), "target data");
    let response = client
        .peer()
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
        .unwrap();
    let ResourceContents::TextResourceContents { text, .. } = &response.contents[0] else {
        panic!("missing output")
    };
    assert_eq!(text, "target data");
    *slot.try_switch(1).unwrap() = WorkspaceRuntime {
        epoch: 2,
        ..Default::default()
    };
    fs::write(host.path().join("note"), "new").unwrap();
    assert!(client.peer().send_request(rewind()).await.is_err());
    assert!(host.path().join("note").exists());
    assert!(client
        .peer()
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
        .is_err());
    drop(client);
    server_task.await.unwrap();
    server.shutdown_shell_tasks().await;
}

#[tokio::test]
async fn missing_remote_lock_utility_cannot_write_either_copy() {
    struct NoLock(Target);
    #[async_trait::async_trait]
    impl BashTransport for NoLock {
        async fn exec(
            &self,
            mut request: BashRequest,
            cancel: CancellationToken,
        ) -> anyhow::Result<ExecStream> {
            request.script.insert_str(0, "flock(){ return 127; }\n");
            self.0.exec(request, cancel).await
        }
    }
    let local = tempfile::tempdir().unwrap();
    let peer = tempfile::tempdir().unwrap();
    fs::write(local.path().join("note"), "local").unwrap();
    fs::write(peer.path().join("note"), "peer").unwrap();
    let mut view = remote(peer.path());
    view.transport = Some(Arc::new(NoLock(Target(peer.path().into()))));
    let slot = WorkspaceSlot::new(view, vec![]);
    let server = WorkspaceMcpServer::standalone(local.path().to_string_lossy())
        .with_workspace_slot(Some(slot.clone()));
    let (client, task) = connect(server.clone(), ClientCapabilities::default()).await;
    let read = json!({"file_path":"note"});
    assert!(call(&client, "Read", read.clone(), true)
        .await
        .contains("peer"));
    let error = call(
        &client,
        "Write",
        json!({"file_path":"note","content":"replaced"}),
        false,
    )
    .await;
    assert!(error.contains("127"), "{error}");
    assert_eq!(
        fs::read_to_string(local.path().join("note")).unwrap(),
        "local"
    );
    assert_eq!(
        fs::read_to_string(peer.path().join("note")).unwrap(),
        "peer"
    );
    assert_eq!(slot.try_acquire().unwrap().epoch, 1);
    assert!(call(&client, "Read", read, true).await.contains("peer"));
    drop(client);
    task.await.unwrap();
    server.shutdown_shell_tasks().await;
}

#[tokio::test]
async fn two_sessions_sharing_a_local_root_only_follow_their_own_switches() {
    let local = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for (dir, content) in [
        (&local, "owner-local"),
        (&a, "builder-a"),
        (&b, "builder-b"),
    ] {
        fs::write(dir.path().join("note"), content).unwrap();
    }
    let one = WorkspaceSlot::default();
    let two = WorkspaceSlot::default();
    let make = |slot| {
        WorkspaceMcpServer::standalone(local.path().to_string_lossy())
            .with_workspace_slot(Some(slot))
    };
    let first = make(one.clone());
    let second = make(two.clone());
    let (left, left_task) = connect(first.clone(), ClientCapabilities::default()).await;
    let (right, right_task) = connect(second.clone(), ClientCapabilities::default()).await;
    let check = |left_expected: &'static str, right_expected: &'static str| {
        let left = &left;
        let right = &right;
        async move {
            let (l, r) = tokio::join!(
                call(left, "Read", json!({"file_path":"note"}), true),
                call(right, "Read", json!({"file_path":"note"}), true),
            );
            assert!(l.contains(left_expected), "{l}");
            assert!(r.contains(right_expected), "{r}");
        }
    };
    check("owner-local", "owner-local").await;
    let pinned = two.try_acquire().unwrap();
    let mut first_peer = remote(a.path());
    first_peer.target_id = "a".into();
    *one.try_switch(0).unwrap() = first_peer;
    check("builder-a", "owner-local").await;
    assert!(two.try_switch(0).is_err());
    let mut second_peer = remote(b.path());
    second_peer.target_id = "b".into();
    second_peer.epoch = 2;
    *one.try_switch(1).unwrap() = second_peer;
    check("builder-b", "owner-local").await;
    drop(pinned);
    *two.try_switch(0).unwrap() = remote(a.path());
    check("builder-b", "builder-a").await;
    *one.try_switch(2).unwrap() = WorkspaceRuntime {
        epoch: 3,
        ..Default::default()
    };
    check("owner-local", "builder-a").await;
    drop((left, right));
    left_task.await.unwrap();
    right_task.await.unwrap();
    first.shutdown_shell_tasks().await;
    second.shutdown_shell_tasks().await;
}
