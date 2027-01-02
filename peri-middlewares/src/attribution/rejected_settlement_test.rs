//! 即便归因注册在权限之前，也只读取放行调用的旧正文与结果。

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};

use peri_agent::agent::react::Reasoning;
use peri_agent::agent::react::ToolCall;
use peri_agent::agent::stages::tool_dispatch;
use peri_agent::agent::stages::SharedToolMap;
use peri_agent::agent::stages::StageContext;
use peri_agent::error::AgentError;
use peri_agent::error::AgentResult;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::middleware::r#trait::Middleware;
use peri_agent::middleware::MiddlewareChain;
use peri_agent::session::tool_catalog::SessionToolCatalog;
use peri_agent::session::FrozenContext;
use peri_agent::session::Session;
use peri_agent::tools::BaseTool;
use peri_agent::tools::ToolContext;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::workspace_io::WorkspaceFileReader;
use crate::workspace_io::WorkspaceReadError;
use crate::ExecuteExtraToolResolver;
use crate::GitAttributionMiddleware;

/// 虚拟工作区：路径的文件名 → 正文。Reader 与 Write 工具共享同一份事实。
type VirtualFs = Arc<Mutex<HashMap<String, String>>>;

fn fs_key(path: &Path) -> String {
    path.file_name()
        .expect("test paths always carry a file name")
        .to_string_lossy()
        .into_owned()
}

struct VirtualFsReader(VirtualFs, Arc<Mutex<Vec<String>>>);

#[async_trait]
impl WorkspaceFileReader for VirtualFsReader {
    async fn read_text(&self, path: &Path) -> Result<String, WorkspaceReadError> {
        self.1.lock().push(fs_key(path));
        self.0
            .lock()
            .get(&fs_key(path))
            .cloned()
            .ok_or(WorkspaceReadError::ReadFailed)
    }
}

struct VirtualWriteTool(VirtualFs);

#[async_trait]
impl BaseTool for VirtualWriteTool {
    fn name(&self) -> &str {
        "Write"
    }

    fn description(&self) -> &str {
        "write into the virtual workspace"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["file_path", "content"]
        })
    }

    async fn invoke(
        &self,
        input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let path = input["file_path"]
            .as_str()
            .expect("Write requires file_path");
        let content = input["content"].as_str().expect("Write requires content");
        self.0
            .lock()
            .insert(fs_key(Path::new(path)), content.to_string());
        Ok("written".to_string())
    }
}

/// 模拟审批中间件：只拒绝指定调用，其余放行。
struct RejectMatchingCall(&'static str);

#[async_trait]
impl Middleware for RejectMatchingCall {
    fn name(&self) -> &str {
        "RejectMatchingCall"
    }

    async fn before_tools_batch(
        &self,
        _state: &mut dyn hook_state::BeforeToolState,
        calls: &[ToolCall],
    ) -> Vec<AgentResult<ToolCall>> {
        calls
            .iter()
            .map(|tool_call| {
                if tool_call.id == self.0 {
                    return Err(AgentError::ToolRejected {
                        tool: tool_call.name.clone(),
                        reason: "rejected by regression fixture".to_string(),
                        cause: peri_acp_types::error::ToolRejectionCause::UserRejected,
                    });
                }
                Ok(tool_call.clone())
            })
            .collect()
    }
}

fn make_context(
    tools: BTreeMap<String, Arc<dyn BaseTool>>,
    chain: MiddlewareChain,
) -> StageContext {
    let session = Session::new(Arc::from("/tmp"), FrozenContext::builder().build(), None);
    let turn = session.start_attempt();
    let shared: SharedToolMap = Arc::new(RwLock::new(tools));
    let catalog = Arc::new(
        SessionToolCatalog::try_new(shared.read().clone(), None)
            .expect("test fixture catalog must be constructible"),
    );
    StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_tools(shared)
        .with_tool_catalog(catalog)
        .with_tool_invocation_resolver(Arc::new(ExecuteExtraToolResolver::default()))
        .with_middleware_chain(Arc::new(chain))
        .build()
}

#[tokio::test]
async fn rejected_write_never_reads_a_baseline() {
    let old_content = "o".repeat(4096);
    let fs: VirtualFs = Arc::new(Mutex::new(HashMap::from([
        ("rejected.txt".to_string(), old_content.clone()),
        ("accepted.txt".to_string(), "old".to_string()),
    ])));

    let reads = Arc::new(Mutex::new(Vec::new()));
    let attribution = GitAttributionMiddleware::new(
        "test-model",
        Arc::new(VirtualFsReader(Arc::clone(&fs), Arc::clone(&reads))),
    );
    let contributions = Arc::clone(&attribution.state);

    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(attribution));
    chain.add(Box::new(RejectMatchingCall("rejected")));

    let write: Arc<dyn BaseTool> = Arc::new(VirtualWriteTool(Arc::clone(&fs)));
    let context = make_context(BTreeMap::from([("Write".to_string(), write)]), chain);

    let reasoning = Reasoning::with_tools(
        "",
        vec![
            ToolCall::new(
                "rejected",
                "Write",
                json!({"file_path": "rejected.txt", "content": "after"}),
            ),
            ToolCall::new(
                "accepted",
                "Write",
                json!({"file_path": "accepted.txt", "content": "new content"}),
            ),
        ],
    );

    let outcome = tool_dispatch::dispatch_tools(
        &context,
        &reasoning,
        &context.runtime.tool_catalog.snapshot(),
        &CancellationToken::new(),
    )
    .await
    .expect("dispatch must settle the rejection as a tool error");

    assert_eq!(outcome.results.len(), 2);
    let result_by_id: HashMap<_, _> = outcome
        .results
        .iter()
        .map(|(_, result)| (result.tool_call_id.as_str(), result))
        .collect();
    assert!(result_by_id["rejected"].is_error);
    assert!(!result_by_id["accepted"].is_error);

    assert_eq!(reads.lock().as_slice(), ["accepted.txt", "accepted.txt"]);

    let contributions = contributions.lock().unwrap();
    assert!(
        !contributions.contributions.contains_key("rejected.txt"),
        "被拒调用不得计入贡献"
    );
    assert_eq!(
        contributions.contributions["accepted.txt"].claude_chars, 11,
        "同批在执行调用必须用自身旧快照计算贡献"
    );
}

#[tokio::test]
async fn cancellation_during_baseline_collection_discards_the_incomplete_batch() {
    struct DelayedRead {
        fs: VirtualFs,
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl WorkspaceFileReader for DelayedRead {
        async fn read_text(&self, path: &Path) -> Result<String, WorkspaceReadError> {
            if fs_key(path) == "pending" {
                self.entered.notify_one();
                return std::future::pending().await;
            }
            self.fs
                .lock()
                .get(&fs_key(path))
                .cloned()
                .ok_or(WorkspaceReadError::ReadFailed)
        }
    }

    let entered = Arc::new(tokio::sync::Notify::new());
    let fs: VirtualFs = Arc::new(Mutex::new(HashMap::from([("file".into(), "old".into())])));
    let attribution = GitAttributionMiddleware::new(
        "test-model",
        Arc::new(DelayedRead {
            fs: fs.clone(),
            entered: entered.clone(),
        }),
    );
    let contributions = Arc::clone(&attribution.state);
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(attribution));
    let write: Arc<dyn BaseTool> = Arc::new(VirtualWriteTool(fs.clone()));
    let context = make_context(BTreeMap::from([("Write".to_string(), write)]), chain);
    let first = ToolCall::new(
        "same-id",
        "Write",
        json!({"file_path":"file", "content":"old"}),
    );
    let second = ToolCall::new(
        "other",
        "Write",
        json!({"file_path":"pending", "content":"x"}),
    );
    let cancel = CancellationToken::new();
    let batch = Reasoning::with_tools("", vec![first.clone(), second]);
    let catalog = context.runtime.tool_catalog.snapshot();
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(
            tool_dispatch::dispatch_tools(&context, &batch, &catalog, &cancel),
            async {
                entered.notified().await;
                cancel.cancel();
            }
        )
    })
    .await
    .expect("cancellation must drop the pending read");
    assert!(matches!(result, Err(AgentError::Interrupted)));
    assert!(contributions.lock().unwrap().contributions.is_empty());

    // 复用调用 ID 后必须只比较新文件，不能继承已取消批次的旧正文。
    fs.lock().clear();
    let next = Reasoning::with_tools("", vec![first]);
    let completed =
        tool_dispatch::dispatch_tools(&context, &next, &catalog, &CancellationToken::new())
            .await
            .unwrap();
    assert!(!completed.results[0].1.is_error);
    assert_eq!(
        contributions.lock().unwrap().contributions["file"].claude_chars,
        3
    );
}
