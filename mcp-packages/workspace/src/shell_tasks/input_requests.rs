//! `tasks/update` 的输入回填语义（SEP-2663）。
//!
//! `tasks/get` 在 `input_required` 状态返回 `inputRequests`；客户端用
//! `tasks/update` 回填 `inputResponses`。Workspace 当前的 Bash 执行器不会在中途
//! 请求输入，因此这里只实现协议语义与状态回收：校验 key、消费未决输入、回到
//! `working` 并广播一次。响应值本身不由 Workspace 解释——未来的生产者负责消费
//! 这些值，本模块只保证它们按任务与 key 归属正确。
//!
//! 校验是原子的：任何非法 key 都不会留下部分消费。已经答过的 key 视为幂等
//! no-op（不比较值），重复提交同一 key 不会报错。

use rmcp::model::InputResponses;
use rmcp::model::TaskPayload;
use rmcp::model::TaskStatus;
use rmcp::ErrorData as McpError;

#[cfg(test)]
use rmcp::model::DetailedTask;
#[cfg(test)]
use rmcp::model::InputRequests;
#[cfg(test)]
use rmcp::model::Task;

use super::ShellTasks;

impl ShellTasks {
    /// 消费一次 `tasks/update`。
    ///
    /// - 未知任务（含 owner 不匹配）→ `unknown task`；
    /// - 任务不在 `input_required` → `no pending input requests`；
    /// - 空回填 → `empty input responses`；
    /// - 未知 key → `unknown input request: <key>`，状态不变；
    /// - 全部合法：清除未决 key，记录已答 key；未决集合清空时回到 `working`
    ///   并广播完整状态（驱动 `notifications/tasks`）。
    pub(crate) fn consume_input_responses(
        &self,
        task_id: &str,
        owner: Option<&str>,
        responses: &InputResponses,
    ) -> Result<(), McpError> {
        let mut state = self.state.lock();
        state.prune_expired(self.retention);
        // owner 过滤与 `tasks/get` 一致：未知任务与他人任务同样不可见。
        if owner.is_some_and(|owner| !state.owned_by(task_id, owner)) {
            return Err(McpError::invalid_params("unknown task", None));
        }
        let input_required = state
            .records
            .get(task_id)
            .map(|record| matches!(record.payload, TaskPayload::InputRequired { .. }))
            .ok_or_else(|| McpError::invalid_params("unknown task", None))?;
        if !input_required {
            return Err(McpError::invalid_params("no pending input requests", None));
        }
        if responses.is_empty() {
            return Err(McpError::invalid_params("empty input responses", None));
        }
        // Validate every key before applying any of them.
        {
            let pending = state.pending_inputs.get(task_id);
            let answered = state.answered_inputs.get(task_id);
            for key in responses.keys() {
                let known = pending.is_some_and(|keys| keys.contains(key))
                    || answered.is_some_and(|keys| keys.contains(key));
                if !known {
                    return Err(McpError::invalid_params(
                        format!("unknown input request: {key}"),
                        None,
                    ));
                }
            }
        }
        let remaining = {
            let pending = state.pending_inputs.entry(task_id.to_owned()).or_default();
            for key in responses.keys() {
                pending.remove(key);
            }
            pending.clone()
        };
        state
            .answered_inputs
            .entry(task_id.to_owned())
            .or_default()
            .extend(responses.keys().cloned());
        let resumed = state.records.get_mut(task_id).map(|record| {
            record.task.last_updated_at = peri_time::now_utc_rfc3339();
            if remaining.is_empty() {
                record.payload = TaskPayload::Working;
                record.task.status = TaskStatus::Working;
                record.task.status_message = Some("Input responses received; task resumed.".into());
            } else if let TaskPayload::InputRequired { input_requests } = &mut record.payload {
                // `tasks/get` must only surface outstanding requests.
                input_requests.retain(|key, _| remaining.contains(key));
            }
            record.clone()
        });
        if remaining.is_empty() {
            state.pending_inputs.remove(task_id);
        }
        drop(state);
        // 只有回到 working 才需要通知：部分回填仍是 input_required，客户端仍
        // 持有剩余 key 的提问。
        if remaining.is_empty() {
            if let Some(detail) = resumed {
                let _ = self.updates.send(detail);
            }
        }
        Ok(())
    }

    /// 测试夹具：直接登记一条 `input_required` 记录（无真实生产者、无进程）。
    /// 生产路径不会产生 `input_required`；wire 级语义只能通过本夹具构造。
    #[cfg(test)]
    pub(crate) fn insert_input_required_for_test(
        &self,
        task_id: &str,
        owner: Option<&str>,
        input_requests: InputRequests,
    ) {
        let now = peri_time::now_utc_rfc3339();
        let detail = DetailedTask::new(
            Task::new(task_id, TaskStatus::InputRequired, &now, &now).with_poll_interval_ms(1000),
            TaskPayload::InputRequired {
                input_requests: input_requests.clone(),
            },
        );
        let mut state = self.state.lock();
        state.prune_expired(self.retention);
        if let Some(owner) = owner {
            state.owners.insert(task_id.to_owned(), owner.to_owned());
        }
        state.records.insert(task_id.to_owned(), detail.clone());
        state
            .pending_inputs
            .insert(task_id.to_owned(), input_requests.keys().cloned().collect());
        state.answered_inputs.remove(task_id);
        drop(state);
        let _ = self.updates.send(detail);
    }

    /// 测试观察点：未决 / 已答 key 的数量（终态后必须都归零）。
    #[cfg(test)]
    pub(crate) fn input_key_counts(&self, task_id: &str) -> (usize, usize) {
        let mut state = self.state.lock();
        state.prune_expired(self.retention);
        (
            state
                .pending_inputs
                .get(task_id)
                .map_or(0, |keys| keys.len()),
            state
                .answered_inputs
                .get(task_id)
                .map_or(0, |keys| keys.len()),
        )
    }
}
