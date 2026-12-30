use peri_agent::middleware::Middleware as _;
use std::path::{Path, PathBuf};

use peri_agent::messages::BaseMessage;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::session::MessageQueue;

use super::{
    async_trait, Arc, GitAttributionMiddleware, Mutex, ToolCall, ToolResult, TOOL_EDIT, TOOL_WRITE,
};

struct MemoryReader {
    text: Mutex<Option<String>>,
    reads: Mutex<Vec<PathBuf>>,
}

#[async_trait]
impl crate::workspace_io::WorkspaceFileReader for MemoryReader {
    async fn read_text(
        &self,
        path: &Path,
    ) -> Result<String, crate::workspace_io::WorkspaceReadError> {
        self.reads.lock().unwrap().push(path.to_path_buf());
        self.text
            .lock()
            .unwrap()
            .clone()
            .ok_or(crate::workspace_io::WorkspaceReadError::ReadFailed)
    }
}

struct TestState {
    queue: MessageQueue,
    baselines: std::collections::HashMap<String, String>,
}

impl hook_state::StateView for TestState {
    fn cwd(&self) -> &str {
        "/execution-only/workspace"
    }
    fn messages(&self) -> &[BaseMessage] {
        &[]
    }
    fn current_step(&self) -> Option<usize> {
        Some(0)
    }
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
        None
    }
}
impl hook_state::QueueState for TestState {
    fn v2_producer(&self) -> peri_agent::session::queue::ProducerQueue<'_> {
        self.queue.producer()
    }
    fn enqueue_v2_message(&self, _msg: peri_agent::session::queue::QueuedMessage) {
        unreachable!()
    }
}
impl hook_state::BeforeToolState for TestState {
    fn baseline_sink(&mut self) -> Option<&mut dyn hook_state::BaselineSink> {
        Some(&mut self.baselines)
    }
}
impl hook_state::AfterToolState for TestState {
    fn take_baseline(&mut self, id: &str) -> Option<String> {
        self.baselines.remove(id)
    }
}

#[tokio::test]
async fn attribution_reads_both_snapshots_from_execution_environment() {
    let reader = Arc::new(MemoryReader {
        text: Mutex::new(Some("same OLD tail".to_string())),
        reads: Mutex::new(Vec::new()),
    });
    let middleware = GitAttributionMiddleware::new("test", reader.clone());
    let mut state = TestState {
        queue: MessageQueue::new(),
        baselines: Default::default(),
    };
    let call = ToolCall::new(
        "edit",
        TOOL_EDIT,
        serde_json::json!({"file_path": "src/file.rs"}),
    );
    middleware
        .before_tools_batch(&mut state, std::slice::from_ref(&call))
        .await
        .remove(0)
        .unwrap();
    *reader.text.lock().unwrap() = Some("same 新内容 tail".to_string());
    let result = ToolResult::success("edit", TOOL_EDIT, "not file contents");
    middleware
        .after_tool(&mut state, &call, &result)
        .await
        .unwrap();
    assert_eq!(
        middleware.state.lock().unwrap().contributions["src/file.rs"].claude_chars,
        3
    );
    assert_eq!(
        *reader.reads.lock().unwrap(),
        vec![
            PathBuf::from("/execution-only/workspace/src/file.rs"),
            PathBuf::from("/execution-only/workspace/src/file.rs"),
        ]
    );
    assert!(state.baselines.is_empty());
}

#[tokio::test]
async fn overlapping_calls_to_same_file_keep_independent_before_snapshots() {
    let reader = Arc::new(MemoryReader {
        text: Mutex::new(Some("one".to_string())),
        reads: Mutex::new(Vec::new()),
    });
    let middleware = GitAttributionMiddleware::new("test", reader.clone());
    let mut state = TestState {
        queue: MessageQueue::new(),
        baselines: Default::default(),
    };
    let first = ToolCall::new(
        "first",
        TOOL_WRITE,
        serde_json::json!({"file_path": "file"}),
    );
    let second = ToolCall::new(
        "second",
        TOOL_WRITE,
        serde_json::json!({"file_path": "file"}),
    );
    middleware
        .before_tools_batch(&mut state, std::slice::from_ref(&first))
        .await
        .remove(0)
        .unwrap();
    *reader.text.lock().unwrap() = Some("two".to_string());
    middleware
        .before_tools_batch(&mut state, std::slice::from_ref(&second))
        .await
        .remove(0)
        .unwrap();
    assert_eq!(state.baselines["first"], "one");
    assert_eq!(state.baselines["second"], "two");
    *reader.text.lock().unwrap() = None;
    middleware
        .after_tool(
            &mut state,
            &first,
            &ToolResult::success("first", TOOL_WRITE, "ok"),
        )
        .await
        .unwrap();
    assert_eq!(state.baselines.len(), 1);
    assert!(middleware.state.lock().unwrap().contributions.is_empty());
}
