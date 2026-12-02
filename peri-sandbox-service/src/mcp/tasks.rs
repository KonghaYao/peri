//! provider 任务活动的只读记账。
//!
//! 与 Bun `runtime/task-activity.ts` 同义：桥**不注入** `peri/taskOwner` /
//! `peri/threadOwner`，只观察外层 JSON-RPC。Bash 请求被取消后结果不确定，必须
//! 用 `shell_task_list` 对账；对账完成前一律视为 busy，idle 扫描不得回收。
//!
//! 观察面刻意保守：只跟踪 `tools/call` 的请求 id 与 `notifications/cancelled`，
//! 不解析工具输出（其中可能包含敏感数据）。后台任务的存在由
//! `shell_task_list` 的 `tasks` 表确认。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, CallToolResponse, ContentBlock};
use rmcp::service::Peer;
use rmcp::RoleClient;
use serde_json::Value;

/// 对账最小间隔（Bun `minProbeMs`）。
const MIN_PROBE_INTERVAL: Duration = Duration::from_secs(1);
/// 对账请求超时；超时按“仍不确定”处理。
const RECONCILE_TIMEOUT: Duration = Duration::from_secs(5);
/// 唯一需要保守处理的工具名。
const BASH_TOOL: &str = "Bash";

#[derive(Default)]
struct State {
    /// 尚未收到取消通知的 `tools/call`，键是 JSON-RPC id 的字符串形式。
    requests: HashMap<String, String>,
    /// 已确认存在（未终态）的 provider 任务。
    tasks: HashSet<String>,
    /// Bash 被取消但尚未对账；保守地视为 busy。
    uncertain: bool,
    last_probe: Option<Instant>,
}

/// 每个沙箱一份的任务记账。
#[derive(Default)]
pub struct TaskTracker {
    state: Mutex<State>,
    probing: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn id_key(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

impl TaskTracker {
    /// 新建空记账。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 观察一条外层 JSON-RPC 消息（请求或通知）。
    pub fn observe(&self, message: &Value) {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return;
        };
        match method {
            "tools/call" => {
                let Some(id) = message.get("id").and_then(id_key) else {
                    return;
                };
                let Some(name) = message.pointer("/params/name").and_then(Value::as_str) else {
                    return;
                };
                lock(&self.state).requests.insert(id, name.to_owned());
            }
            "notifications/cancelled" => {
                let Some(request_id) = message.pointer("/params/requestId").and_then(id_key) else {
                    return;
                };
                let mut state = lock(&self.state);
                if state.requests.remove(&request_id).as_deref() == Some(BASH_TOOL) {
                    state.uncertain = true;
                }
            }
            _ => {}
        }
    }

    /// 当前是否必须阻止 idle 回收。
    #[must_use]
    pub fn is_busy(&self) -> bool {
        let state = lock(&self.state);
        state.uncertain || !state.tasks.is_empty()
    }

    /// 距上次对账是否已过最小间隔。
    fn probe_due(&self) -> bool {
        let state = lock(&self.state);
        state
            .last_probe
            .is_none_or(|last| last.elapsed() >= MIN_PROBE_INTERVAL)
    }

    fn mark_probe(&self) {
        lock(&self.state).last_probe = Some(Instant::now());
    }

    /// 在后台跑一次 `shell_task_list` 对账；同一时刻最多一个。
    pub fn spawn_reconcile(self: &Arc<Self>, peer: Peer<RoleClient>) {
        if !self.probe_due() || self.probing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.mark_probe();
        let tracker = Arc::clone(self);
        tokio::spawn(async move {
            tracker.reconcile(peer).await;
            tracker.probing.store(false, Ordering::Release);
        });
    }

    /// 对账：只有 `unknown === false` 且任务表为空时清除不确定状态。
    async fn reconcile(&self, peer: Peer<RoleClient>) {
        let request = CallToolRequestParams::new("shell_task_list");
        let result = tokio::time::timeout(RECONCILE_TIMEOUT, peer.call_tool_once(request)).await;
        let Ok(Ok(CallToolResponse::Complete(result))) = result else {
            return;
        };
        if result.is_error == Some(true) {
            return;
        }
        let Some(text) = result.content.iter().find_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        }) else {
            return;
        };
        let Ok(list) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if list.get("unknown").and_then(Value::as_bool) != Some(false) {
            return;
        }
        let Some(tasks) = list.get("tasks").and_then(Value::as_array) else {
            return;
        };
        let tasks: HashSet<String> = tasks
            .iter()
            .filter_map(|task| task.get("taskId").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        // 任一条 task 缺少 id 时不能声称已对账。
        if tasks.len()
            != list
                .get("tasks")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        {
            return;
        }
        let mut state = lock(&self.state);
        state.uncertain = false;
        state.tasks = tasks;
    }

    /// 测试/诊断：已跟踪的任务数。
    #[must_use]
    pub fn tracked_tasks(&self) -> usize {
        lock(&self.state).tasks.len()
    }
}

#[cfg(test)]
#[path = "tasks_test.rs"]
mod tests;
