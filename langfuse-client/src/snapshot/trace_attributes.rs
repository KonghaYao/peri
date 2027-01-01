//! 跨批次的 trace 归属。按源 trace ID 登记，入队时冻结，不依赖根 span 的发送顺序。

use super::{
    account_tree, IngestionEvent, LangfuseError, MemoryBudget, MemoryPermit, TelemetryEvent,
};
use crate::types::TraceBody;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fmt;
use std::mem::size_of;
use std::sync::Arc;

/// 同一部署的 trace 属性登记。只保存五项可传播字段，绝不复制根 input/output 或连接配置。
pub struct TraceAttributeRegistry {
    budget: Arc<MemoryBudget>,
    active: Mutex<HashMap<String, Arc<TraceAttributes>>>,
}

pub(crate) struct TraceAttributes {
    pub(crate) name: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) user_id: Option<String>,
    pub(crate) tags: Option<Vec<String>>,
    pub(crate) metadata: Option<serde_json::Value>,
    _permit: MemoryPermit,
}

impl fmt::Debug for TraceAttributeRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraceAttributeRegistry")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for TraceAttributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraceAttributes").finish_non_exhaustive()
    }
}

impl TraceAttributeRegistry {
    pub(crate) fn new(budget: Arc<MemoryBudget>) -> Self {
        Self {
            budget,
            active: Mutex::default(),
        }
    }

    /// 注册前先为共享投影预约一次 retained，最后一个已入队事件释放引用时归还。
    pub fn register(&self, trace: &TraceBody) -> Result<(), LangfuseError> {
        let id = trace
            .id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| LangfuseError::Config("trace attributes require a trace ID".into()))?;
        let mut bytes = size_of::<TraceAttributes>()
            + size_of::<(String, Arc<TraceAttributes>)>()
            + 2 * size_of::<usize>();
        bytes = bytes.saturating_add(id.len());
        for value in [&trace.name, &trace.session_id, &trace.user_id]
            .into_iter()
            .flatten()
        {
            bytes = bytes.saturating_add(value.len());
        }
        if let Some(tags) = &trace.tags {
            for tag in tags {
                bytes = bytes
                    .saturating_add(size_of::<String>())
                    .saturating_add(tag.len());
            }
        }
        if let Some(metadata) = &trace.metadata {
            account_tree(metadata, &mut bytes)?;
        }
        let permit = self.budget.try_reserve(bytes)?;
        let attributes = Arc::new(TraceAttributes {
            name: trace.name.clone(),
            session_id: trace.session_id.clone(),
            user_id: trace.user_id.clone(),
            tags: trace.tags.clone(),
            metadata: trace.metadata.clone(),
            _permit: permit,
        });
        self.active.lock().insert(id.to_owned(), attributes);
        Ok(())
    }

    /// 最后一个生产者释放 trace。已入队事件（包括仍在准备 input 的事件）不再查表。
    pub fn retire(&self, trace_id: &str) {
        self.active.lock().remove(trace_id);
    }

    pub(crate) fn bind(&self, event: &mut TelemetryEvent) {
        let id = match &event.event {
            IngestionEvent::SpanCreate { body, .. } => body.trace_id.as_ref(),
            IngestionEvent::GenerationCreate { body, .. } => body.trace_id.as_ref(),
            IngestionEvent::ObservationCreate { body, .. } => body.trace_id.as_ref(),
            IngestionEvent::EventCreate { body, .. } => body.trace_id.as_ref(),
            // 根只借登记区分完整轮次与独立的时点 trace，不重复追加自身属性。
            IngestionEvent::TraceCreate { body, .. } => body.id.as_ref(),
            _ => None,
        };
        event.trace = id.and_then(|id| self.active.lock().get(id).cloned());
    }
}

impl TelemetryEvent {
    /// 仅检查 Peri 已登记的内联父节点。直接事件、Generation 及文件快照仍走原交付路径。
    /// 双写 I/O 和字符串转义会放大请求，单条超限时再拆批也无法保留父节点。
    pub(crate) fn omit_oversized_parent_content(&mut self, max_encoded_bytes: usize) {
        if self.trace.is_none() || self.input.is_some() || self.output.is_some() {
            return;
        }
        let has_content = match &self.event {
            IngestionEvent::TraceCreate { body, .. } => {
                body.input.is_some() || body.output.is_some()
            }
            IngestionEvent::ObservationCreate { body, .. }
                if body.r#type == crate::ObservationType::Agent
                    && body.parent_observation_id == body.trace_id =>
            {
                body.input.is_some() || body.output.is_some()
            }
            IngestionEvent::EventCreate { body, .. }
                if body.name.as_deref() == Some(crate::types::EventBody::TRACE_RESULT) =>
            {
                body.input.is_some() || body.output.is_some()
            }
            _ => false,
        };
        if !has_content
            || !matches!(
                crate::encoding::measure_otlp(std::slice::from_ref(self), max_encoded_bytes),
                Err(LangfuseError::PayloadTooLarge { .. })
            )
        {
            return;
        }
        tracing::warn!(
            max_encoded_bytes,
            "turn parent exceeds OTLP limit, omitting input and output"
        );
        match &mut self.event {
            IngestionEvent::TraceCreate { body, .. } => {
                body.input = None;
                body.output = None;
            }
            IngestionEvent::ObservationCreate { body, .. } => {
                body.input = None;
                body.output = None;
            }
            IngestionEvent::EventCreate { body, .. } => {
                // 明确清空继承的阶段内容，不能把队列统计当作用户问题。
                body.input = Some(serde_json::Value::Null);
                body.output = Some(serde_json::Value::Null);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "trace_attributes_test.rs"]
mod tests;
