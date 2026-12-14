//! 挂起注入与自动会话标题的接线。

use std::sync::Arc;

use peri_acp_types::messages::MessageContent;

use super::super::session_title::SessionTitle;
use super::{AcpServerConfig, SharedSessions};
use crate::transport::AcpTransport;

/// 挂起注入不经过 prompt_turn，也不在输入邮箱记录里，交付事件不会补发；
/// 必须在此显式进入同一命名入口，否则该输入永远不触发标题。
pub(super) async fn observe_suspended_title(
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
    session_id: &str,
    content: &MessageContent,
) {
    let naming = {
        let mut states = sessions.lock().await;
        states.get_mut(session_id).map(|state| {
            let slot = Arc::clone(&state.title.get_or_insert_with(Default::default).slot);
            let enabled = state
                .frozen
                .as_ref()
                .map(|frozen| frozen.meta_harness().session_title_enabled)
                .unwrap_or(true);
            SessionTitle::new(slot, session_id, cfg, transport, enabled)
        })
    };
    if let Some(naming) = naming {
        naming.observe(content);
    }
}
