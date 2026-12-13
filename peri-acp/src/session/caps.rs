//! initialize 协商与 session capability 投影；状态仍由 SessionManager 唯一持有。

use std::sync::Arc;

use dashmap::DashMap;
use peri_acp_types::PeriCaps;

use super::SessionManager;

impl SessionManager {
    /// initialize handler 调用：暂存 capabilities._meta 中的 peri caps。
    pub fn set_pending_caps(&self, caps: PeriCaps) {
        *self.inner.pending_caps.lock() = Some(caps);
    }

    /// 返回当前 ACP 连接在 initialize 阶段协商的进程级能力。
    /// host 级事件没有 session identity，必须读取此快照而不能回退到任意
    /// session registry 条目。
    pub fn negotiated_caps(&self) -> PeriCaps {
        self.inner.pending_caps.lock().clone().unwrap_or_default()
    }

    /// Host 使用最后一次成功握手的能力。未经过连接的直接内部调用可访问全部能力。
    pub fn effective_host_caps(&self) -> PeriCaps {
        self.inner
            .pending_caps
            .lock()
            .clone()
            .unwrap_or_else(PeriCaps::all_enabled)
    }

    /// 模拟真实连接登记协商后的能力，未声明的能力保持关闭。
    #[cfg(test)]
    pub fn consume_pending_caps(&self, session_id: &str) -> PeriCaps {
        let caps = self.inner.pending_caps.lock().clone().unwrap_or_default();
        self.inner
            .caps_registry
            .insert(session_id.to_string(), caps.clone());
        caps
    }

    /// Sending point 调用：读取 session 的 peri caps。
    /// 未设置时返回默认值（全 false）。
    pub fn get_caps(&self, session_id: &str) -> PeriCaps {
        self.inner
            .caps_registry
            .get(session_id)
            .map(|r| r.clone())
            .unwrap_or_default()
    }

    /// 获取 caps_registry 的 Arc clone，用于传递给 TransportEventSink
    /// 等需独立访问 registry 的组件。
    pub fn caps_registry(&self) -> Arc<DashMap<String, PeriCaps>> {
        self.inner.caps_registry.clone()
    }

    /// 会话首次发布时记录本次连接的协商值。握手只允许在首个业务请求前重试，
    /// 创建、恢复、派生多个会话都复用最后一次成功的结果。
    pub fn ensure_session_caps(&self, session_id: &str) -> PeriCaps {
        self.inner
            .caps_registry
            .entry(session_id.to_owned())
            .or_insert_with(|| self.effective_host_caps())
            .value()
            .clone()
    }
}
