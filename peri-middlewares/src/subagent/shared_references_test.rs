//! 真实 v5 MCP、SQLite 线程与后台收件链；仅两层模型使用脚本。
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use peri_acp_types::builtin_mcp::{BUILTIN_V5_CAPABILITIES_ENV, BUILTIN_V5_SERVER_NAME};
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::meta_harness::ExecutionProfile;
use peri_agent::messages::{BaseMessage, ToolCallRequest};
use peri_agent::tools::BaseTool;
use serde_json::{json, Value};

use super::tests::HostFixture;
use crate::mcp::builtin::{context::BuiltinInstanceContext, runtime};
use crate::mcp::client::{self, McpServiceWrapper};
use crate::mcp::{
    ClientStatus, ConfigSource, McpAgentRegistry, McpCapabilityProfile, McpClientHandle,
    McpClientPool,
};
use crate::subagent::{test_support, SubAgentMiddleware};

struct Workspace {
    pool: Arc<McpClientPool>,
    service: McpServiceWrapper,
    supervisor: runtime::BuiltinInstanceSupervisor,
}

impl Workspace {
    async fn connect(cwd: &Path, root: &Path) -> Self {
        let server = BUILTIN_V5_SERVER_NAME;
        let context = BuiltinInstanceContext::new(cwd.to_string_lossy().into_owned())
            .with_workspace_root(root.to_path_buf())
            .with_workspace_resources(peri_mcp_workspace::WorkspaceResourcesInput::new());
        let env = HashMap::from([(
            BUILTIN_V5_CAPABILITIES_ENV.to_string(),
            "workspace,kanban".to_string(),
        )]);
        let (io, supervisor) =
            runtime::spawn_builtin_transport_with_context(server, &context, &env)
                .expect("workspace and kanban")
                .into_parts();
        let service = client::serve_client_auto(
            io,
            &McpCapabilityProfile::disabled(),
            Duration::from_secs(5),
        )
        .await
        .expect("handshake timeout")
        .expect("handshake");
        let peer = service.peer().clone();
        let handle = McpClientHandle {
            name: server.into(),
            call_gate: Default::default(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            tools: peer.list_all_tools().await.expect("tools/list"),
            resources: peer.list_all_resources().await.expect("resources/list"),
            peer: Some(peer),
            status: ClientStatus::Connected,
            oauth_status: Default::default(),
            source: Some(ConfigSource::Builtin {
                instance: server.into(),
            }),
            url: None,
            skills_capable: false,
        };
        let mut pool = McpClientPool::new_pending();
        pool.resource_cache = crate::mcp::resource_cache::McpResourceCache::isolated_for_test();
        pool.clients.write().insert(server.into(), Arc::new(handle));
        Self {
            pool: Arc::new(pool),
            service,
            supervisor,
        }
    }

    async fn board(&self, args: Value) -> Value {
        let text = self
            .pool
            .call_instance_tool("kanban", "Kanban", args, None)
            .await
            .expect("Kanban tools/call");
        serde_json::from_str(&text).expect("kanban JSON")
    }

    async fn close(mut self) {
        self.pool.clients.write().clear();
        let _ = self
            .service
            .close_with_timeout(Duration::from_millis(500))
            .await;
        let status = self
            .supervisor
            .close(runtime::BUILTIN_CONVERGE_TIMEOUT)
            .await;
        assert!(!matches!(
            status.server,
            runtime::BuiltinServerExit::AbortedAfterTimeout
        ));
    }
}

const BOARD_MARKER: &str = "shared-task-visible-through-query";
const FILE_MARKER: &str = "brief-available-only-through-read";
const DECOY: &str = "wrong-brief-from-working-directory";
const BRIEF: &str = "docs/brief.md";
const ITEM: &str = "implement selected check";
const OTHER_ITEM: &str = "inspect unrelated check";
const WORKER_DONE: &str = "worker-confirmed-board-and-brief";
const LEAD_DONE: &str = "lead-received-worker-confirmation";

#[derive(Debug)]
struct Call {
    lead: bool,
    tools: Vec<String>,
    prompt: String,
    messages: String,
}

#[derive(Clone)]
struct Script {
    lead: bool,
    turn: Arc<AtomicUsize>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Script {
    async fn respond(
        &self,
        request: peri_model::ModelRequest,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
        let history = test_support::base_messages(&request);
        assert!(
            !request.messages.iter().any(|message| matches!(
                message,
                peri_model::ModelMessage::User { content }
                    if content.iter().any(|block| matches!(block, peri_model::ContentBlock::Image { .. }))
            )),
            "named lead and worker must not inherit the coordinator's image"
        );
        let prompt = history
            .iter()
            .filter(|message| matches!(message, BaseMessage::Human { .. }))
            .map(BaseMessage::content)
            .find(|text| text.contains("\nRead "))
            .unwrap_or_default();
        let messages = history
            .iter()
            .map(BaseMessage::content)
            .collect::<Vec<_>>()
            .join("\n");
        let tools = test_support::defined_tools(&request)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        self.calls.lock().push(Call {
            lead: self.lead,
            tools,
            prompt: prompt.clone(),
            messages: messages.clone(),
        });
        // 只有脚本模型知道这两句简短交接语的写法。没有向模型工厂注入卡片信息。
        let Some((assignment, path)) = prompt.split_once("\nRead ") else {
            return test_support::text_events("missing file reference");
        };
        let mut ids = assignment.split_whitespace().skip(1);
        let Some(task) = ids.next() else {
            return test_support::text_events("missing card reference");
        };
        match (self.lead, self.turn.fetch_add(1, Ordering::SeqCst)) {
            (_, 0) => test_support::tool_events(vec![
                ToolCallRequest::new(
                    "card-read",
                    "Kanban",
                    json!({"action":"get_task","task_id":task,"view":"full"}),
                ),
                ToolCallRequest::new("brief-read", "Read", json!({"file_path":path})),
            ]),
            (lead, 1) if messages.contains(FILE_MARKER) => {
                let card = history.iter().find_map(|message| match message {
                    BaseMessage::Tool {
                        is_error: false, ..
                    } => {
                        // The model sees the MCP payload followed by a separate
                        // execution status line. Read only the returned JSON object.
                        message.content().lines().find_map(|line| {
                            serde_json::from_str::<Value>(line)
                                .ok()
                                .filter(|card| card["task"]["id"] == task)
                        })
                    }
                    _ => None,
                });
                let Some(card) = card else {
                    return test_support::text_events("missing task details");
                };
                let selected = &card["task"]["items"][0];
                let item = selected["id"].as_str().unwrap();
                if !lead {
                    if ids.next() != Some(item) || selected["text"] != ITEM {
                        return test_support::text_events("wrong acceptance item");
                    }
                    return test_support::tool_events(vec![ToolCallRequest::new(
                        "board-read",
                        "Kanban",
                        json!({"action":"query"}),
                    )]);
                }
                let prompt = format!("Implement {task} {item}\nRead {path}");
                test_support::tool_events(vec![ToolCallRequest::new(
                    "assign-work",
                    "Agent",
                    json!({"subagent_type":"general-purpose","prompt":prompt}),
                )])
            }
            (true, _) if messages.contains(WORKER_DONE) => test_support::text_events(LEAD_DONE),
            (false, _) if messages.contains(BOARD_MARKER) && messages.contains(FILE_MARKER) => {
                test_support::text_events(WORKER_DONE)
            }
            _ => test_support::text_events("no confirmation yet"),
        }
    }
}
test_support::fixture_model_impl!(Script);

#[tokio::test]
async fn kanban_lead_delegates_one_item_and_collects_worker_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let cwd = path.join("package");
    std::fs::create_dir(path.join("docs")).unwrap();
    std::fs::write(path.join(BRIEF), FILE_MARKER).unwrap();
    std::fs::create_dir_all(cwd.join("docs")).unwrap();
    std::fs::write(cwd.join(BRIEF), DECOY).unwrap();
    let workspace = Workspace::connect(&cwd, path).await;
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let host = HostFixture::open_in_with_host(&cwd, "kanban-root", |host| {
        host.mcp_pool = Some(workspace.pool.clone());
        host.bg_event_sender = Some(events);
    })
    .await;
    workspace
        .board(json!({"action":"create_task","title":BOARD_MARKER}))
        .await;
    let task = workspace
        .board(json!({
            "action":"create_task","title":"Project checks",
            "acceptance":[ITEM,OTHER_ITEM]
        }))
        .await;
    let task_id = task["task"]["id"].as_str().unwrap().to_string();
    workspace
        .board(json!({
            "action":"update_task", "task_id":task_id, "status":"ready"
        }))
        .await;
    let detail = workspace
        .board(json!({
            "action":"get_task", "task_id":task_id, "view":"full"
        }))
        .await;
    let selected = detail["task"]["items"][0]["id"].as_str().unwrap();
    let brief = path.join(BRIEF);
    let prompt = format!("Lead {task_id}\nRead {}", brief.display());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let models = AtomicUsize::new(0);
    let parent_tools = crate::assembly::open_builtin_bridges(
        &workspace.pool,
        &std::collections::HashSet::new(),
        ExecutionProfile::Child,
    );
    let tool = host.bind(
        SubAgentMiddleware::new(
            parent_tools,
            None,
            Arc::new(move |_| {
                test_support::fixture_source(
                    Arc::new(Script {
                        lead: models.fetch_add(1, Ordering::SeqCst) == 0,
                        calls: observed.clone(),
                        turn: Arc::default(),
                    }),
                    "fixture-scripted",
                )
            }),
        )
        .build_tool(&host.cwd)
        .with_mcp_agents(
            Some(Arc::new(McpAgentRegistry::new(workspace.pool.clone()))),
            None,
        ),
    );
    for field in ["kanban", "brief_file", "item_id"] {
        assert!(tool.parameters()["properties"].get(field).is_none());
    }
    let root_messages = [BaseMessage::human(vec![
        peri_agent::messages::ContentBlock::image_base64(
            "image/png",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",
        ),
    ])];
    host.fixture
        .append_messages(&host.parent_id, &root_messages)
        .await
        .expect("persist coordinator image");
    let receipt = tool
        .invoke(
            json!({"subagent_type":"lead", "prompt":prompt}),
            host.context_with(&root_messages, "assign-lead".into()),
        )
        .await
        .expect("dispatch the built-in lead using the ordinary Agent prompt");
    let completion = host.wait_background_completion().await;
    let root = host.fixture.load_messages(&host.parent_id).await.unwrap();
    assert_eq!(
        root[0].message_content(),
        root_messages[0].message_content()
    );
    let tree = host
        .fixture
        .list_session_threads(&host.parent_id)
        .await
        .unwrap();
    drop(tool);
    workspace.close().await;

    let calls = calls.lock();
    assert!(
        completion.success && completion.output.contains(LEAD_DONE),
        "root must receive lead result: {:?}, calls: {calls:?}",
        completion.output
    );
    let lead = calls.iter().find(|call| call.lead).expect("lead");
    let worker = calls.iter().find(|call| !call.lead).expect("worker");
    assert_eq!(lead.prompt, prompt);
    assert_eq!(
        worker.prompt,
        format!("Implement {task_id} {selected}\nRead {}", brief.display())
    );
    for call in [lead, worker] {
        assert!(call.tools.iter().any(|tool| tool == "Kanban"));
        assert!(call.tools.iter().any(|tool| tool == "Read"));
        assert_eq!(call.tools.iter().any(|tool| tool == "Agent"), call.lead);
        assert!(!call.messages.contains(ITEM));
        assert!(!call.messages.contains(OTHER_ITEM));
        assert!(!call.messages.contains("Project checks"));
        assert!(!call.messages.contains(BOARD_MARKER));
        assert!(!call.messages.contains(FILE_MARKER));
    }
    assert!(!lead.messages.contains(selected));
    assert!(calls.iter().all(|call| !call.messages.contains(DECOY)));
    let lead_id = completion.child_thread_id.as_deref().unwrap();
    assert!(receipt.contains(lead_id));
    assert_eq!(tree.len(), 3, "only root, lead and worker");
    assert!(tree
        .iter()
        .any(|meta| meta.id == lead_id && meta.parent_thread_id.as_ref() == Some(&host.parent_id)));
    let worker = tree
        .iter()
        .find(|meta| meta.parent_thread_id.as_deref() == Some(lead_id))
        .expect("worker thread belongs to the lead");

    // lead 和 worker 的启动事件必须各自绑定到直接父级的工具调用。
    let mut lifecycle = Vec::new();
    while let Ok(event) = received.try_recv() {
        match event.payload() {
            ExecutorEvent::SubagentStarted {
                instance_id,
                parent_tool_call_id,
                ..
            } => lifecycle.push((instance_id.clone(), parent_tool_call_id.clone())),
            ExecutorEvent::SubagentStopped {
                instance_id,
                is_error,
                ..
            } => {
                assert!(!is_error);
                lifecycle.push((instance_id.clone(), None));
            }
            _ => {}
        }
    }
    assert_eq!(
        lifecycle,
        [
            (lead_id.to_owned(), Some("assign-lead".into())),
            (worker.id.clone(), Some("assign-work".into())),
            (worker.id.clone(), None),
            (lead_id.to_owned(), None),
        ]
    );
}
