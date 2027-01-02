//! Async Compact 历史提交后的唯一快照发布点。
//!
//! 重建并校验整份候选，再按原始准入字节 CAS。只有持久化成功才尝试替换热态。

use std::sync::Arc;

use peri_acp_types::session_resources::{FrozenSnapshotBytes, SessionResources};
use peri_acp_types::thread::ThreadId;
use peri_agent::session::exec::executor::{FrozenRefresh, FrozenSessionData, LiveFrozenSnapshot};

use super::SharedSessions;
use crate::session::frozen_snapshot::{decode_frozen_snapshot, encode_frozen_snapshot};

struct AttemptRefresh {
    sessions: SharedSessions,
    session_id: String,
    thread: ThreadId,
    generation: u64,
    cwd: String,
    environment: Arc<crate::host::workspace::SessionEnvironment>,
    peri_config: Arc<parking_lot::RwLock<crate::provider::PeriConfig>>,
    resources: Arc<dyn SessionResources>,
    manager: crate::session::SessionManager,
    host_policy: Option<(crate::host::assemble::HostCapabilities, bool)>,
    /// 按原始字节串行化同一 turn 的刷新，避免重编码旧格式或带入热态限制。
    expected: tokio::sync::Mutex<FrozenSnapshotBytes>,
    /// 当前 turn 的共享热态句柄（链、Session、渲染闭包读取）。
    attempt_live: LiveFrozenSnapshot,
    /// 会话级热态句柄（workflow 执行器跨 turn 读取）。
    session_live: LiveFrozenSnapshot,
}

/// 为当前 prompt turn 绑定宿主刷新端口。
///
/// 关闭项目指令面的会话（含 ACP 冷恢复的隐藏子线程）与无执行环境的会话不绑定，
/// 因此不会触发任何 workspace 读取。
pub(in crate::host) async fn attach(
    sessions: &SharedSessions,
    config: &crate::host::AcpServerConfig,
    id: &str,
    thread: ThreadId,
    generation: u64,
    cwd: String,
    mut frozen: FrozenSessionData,
) -> FrozenSessionData {
    if !peri_agent::session::factory::project_instruction_refresh_allowed(
        &frozen.meta_harness().disabled_middlewares,
    ) {
        return frozen;
    }
    let inputs = sessions
        .lock()
        .await
        .get(id)
        .filter(|state| state.session_generation == generation)
        .and_then(|state| Some((state.environment.clone()?, state.frozen_bytes.clone()?)));
    let Some((environment, expected)) = inputs else {
        return frozen;
    };
    let attempt_live = LiveFrozenSnapshot::default();
    let session_live = environment.live_frozen();
    let port = Arc::new(AttemptRefresh {
        sessions: sessions.clone(),
        session_id: id.to_owned(),
        thread,
        generation,
        cwd,
        environment,
        peri_config: config.peri_config.clone(),
        resources: config.session_resources.clone(),
        manager: config.session_manager.clone(),
        host_policy: config
            .workspace_assembly
            .as_ref()
            .map(|source| (source.capabilities, source.bare)),
        expected: tokio::sync::Mutex::new(expected),
        attempt_live: attempt_live.clone(),
        session_live,
    });
    frozen = frozen.with_live_snapshot(attempt_live);
    frozen.refresh = Some(FrozenRefresh(Arc::new(move || {
        Box::pin(port.clone().publish())
    })));
    frozen
}

impl AttemptRefresh {
    async fn publish(self: Arc<Self>) -> Result<FrozenSessionData, String> {
        let mut expected = self.expected.lock().await;
        let current = |state: &crate::host::SessionState| {
            state.session_generation == self.generation
                && !state.closing
                && state.close_in_flight == 0
        };
        if !self
            .sessions
            .lock()
            .await
            .get(&self.session_id)
            .is_some_and(current)
        {
            return Err("session is no longer live".into());
        }

        let prior = decode_frozen_snapshot(expected.as_str())
            .map_err(|error| format!("invalid saved snapshot: {error}"))?;
        let canonical = |snapshot: &FrozenSessionData| {
            encode_frozen_snapshot(snapshot)
                .map_err(|error| format!("snapshot encode failed: {error}"))
        };

        let pool = self
            .environment
            .cfg
            .mcp_pool
            .as_ref()
            .ok_or("workspace pool unavailable")?;
        let (instructions, docs) = pool
            .read_compact_inputs(&self.session_id, &prior.meta_harness().enabled_sections)
            .await
            .map_err(|error| format!("workspace read failed: {error}"))?;
        let skills = self
            .environment
            .read_skill_catalog()
            .await
            .map_err(|error| format!("skill catalog unavailable: {error}"))?;
        let language = self.peri_config.read().config.language.clone();
        let candidate = self
            .manager
            .rebuild_after_full(&prior, &self.cwd, language, instructions, docs, &skills)
            .map_err(|reason| format!("snapshot rebuild failed: {reason}"))?;
        let encoded = canonical(&candidate)?;
        let decoded = decode_frozen_snapshot(&encoded)
            .map_err(|error| format!("invalid rebuilt snapshot: {error}"))?;
        if canonical(&decoded)? != encoded {
            return Err("noncanonical rebuilt snapshot".into());
        }

        if !self
            .sessions
            .lock()
            .await
            .get(&self.session_id)
            .is_some_and(current)
        {
            return Err("session is no longer live".into());
        }
        let next = FrozenSnapshotBytes::new(encoded);
        self.resources
            .replace_frozen_if_equal(&self.thread, &expected, &next)
            .await
            .map_err(|error| format!("snapshot CAS failed: {error}"))?;
        *expected = next.clone();

        let live = match self.host_policy {
            Some((capabilities, bare)) => capabilities.restrict_frozen(decoded, bare),
            None => decoded,
        };
        let mut states = self.sessions.lock().await;
        // 已提交后不能因临时关闭闸门丢掉热态：关闭请求失败时，同一代仍可继续执行。
        let state = live_update_target(&mut states, &self.session_id, self.generation)?;
        state.frozen = Some(live.clone());
        state.frozen_bytes = Some(next);
        self.attempt_live.set(live.clone());
        self.session_live.set(live.clone());
        Ok(live)
    }
}

/// 校验 CAS 后热态更新的目标；拒绝原因保持可区分，便于日志定位已关闭 / 换代 / 正在关闭。
fn live_update_target<'a>(
    states: &'a mut std::collections::HashMap<String, crate::host::SessionState>,
    session_id: &str,
    generation: u64,
) -> Result<&'a mut crate::host::SessionState, String> {
    let Some(state) = states.get_mut(session_id) else {
        return Err("snapshot persisted; session closed before live update".into());
    };
    if state.session_generation != generation {
        return Err("snapshot persisted; session generation changed before live update".into());
    }
    if state.closing {
        return Err("snapshot persisted; session closing before live update".into());
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_update_rejections_are_distinct_and_leave_state_untouched() {
        let state = crate::host::SessionState::view_only(
            "session-1".into(),
            "session-1".into(),
            "/tmp".into(),
        );
        let generation = state.session_generation;
        let mut states = std::collections::HashMap::from([("session-1".to_owned(), state)]);
        let missing = live_update_target(&mut states, "missing", generation)
            .err()
            .expect("missing session");
        assert!(missing.contains("session closed"), "{missing}");
        let changed = live_update_target(&mut states, "session-1", generation + 1)
            .err()
            .expect("changed generation");
        assert!(changed.contains("generation changed"), "{changed}");
        states.get_mut("session-1").unwrap().closing = true;
        let closing = live_update_target(&mut states, "session-1", generation)
            .err()
            .expect("closing session");
        assert!(closing.contains("closing"), "{closing}");
        assert!(states.get("session-1").unwrap().frozen.is_none());
        states.get_mut("session-1").unwrap().closing = false;
        assert!(live_update_target(&mut states, "session-1", generation).is_ok());
    }
}
