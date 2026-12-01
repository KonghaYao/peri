//! Session-owned naming. The store decides whether an automatic result may be published.
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session_resources::{SessionMetaPatch, SessionResources};
use peri_agent::session::title;
use tokio_util::sync::CancellationToken;

use super::task_scope::{HostTaskKind, HostTaskOwnerKind, HostTaskSpawner};
use super::{notify, AcpServerConfig};
use crate::provider::LlmProvider;
use crate::transport::{types::AcpError, AcpTransport};
use serde_json::{json, Value};

const MAX_ATTEMPTS: u8 = 2;

/// Only these bounded input excerpts live past delivery. Idle and named sessions have no task.
#[derive(Default)]
struct Attempts {
    used: u8,
    running: bool,
    previous: Option<String>,
    following: Option<String>,
}

impl Attempts {
    fn offer(&mut self, content: &MessageContent) -> Option<String> {
        if self.used == MAX_ATTEMPTS {
            return None;
        }
        let text = title::seed(content)?;
        if self.previous.as_ref() == Some(&text) {
            return None;
        }
        if self.running {
            self.following = Some(text);
            return None;
        }
        Some(self.start(text))
    }

    fn start(&mut self, text: String) -> String {
        self.running = true;
        self.used += 1;
        if let Some(first) = self.previous.take() {
            format!("{first}\n\n{text}")
        } else {
            self.previous = Some(text.clone());
            text
        }
    }

    fn finish(&mut self, named: bool) -> Option<String> {
        self.running = false;
        if named || self.used == MAX_ATTEMPTS {
            self.used = MAX_ATTEMPTS;
            self.previous = None;
            self.following = None;
            return None;
        }
        self.following.take().map(|next| self.start(next))
    }
}

/// Dropping the attached session or rewinding cancels its outstanding request.
#[derive(Default)]
pub(crate) struct TitleOwner {
    pub(super) slot: Arc<TitleSlot>,
}

impl Drop for TitleOwner {
    fn drop(&mut self) {
        self.slot.cancel();
    }
}

#[derive(Default)]
pub(crate) struct TitleSlot {
    attempts: Mutex<Attempts>,
    // Commit and notify in the same order as /rename. No gate is held during inference.
    publication: tokio::sync::Mutex<()>,
    stop: CancellationToken,
}

impl TitleSlot {
    pub(super) fn cancel(&self) {
        self.stop.cancel();
        self.attempts.lock().finish(true);
    }
}

#[derive(Clone)]
pub(crate) struct SessionTitle {
    slot: Arc<TitleSlot>,
    session_id: String,
    resources: Arc<dyn SessionResources>,
    transport: Arc<dyn AcpTransport>,
    spawner: HostTaskSpawner,
    config: Arc<parking_lot::RwLock<crate::provider::PeriConfig>>,
    provider: Arc<parking_lot::RwLock<LlmProvider>>,
    route: Option<peri_acp_types::model::ModelTransportRoute>,
}

impl SessionTitle {
    pub(crate) fn new(
        slot: Arc<TitleSlot>,
        id: &str,
        cfg: &AcpServerConfig,
        transport: &Arc<dyn AcpTransport>,
    ) -> Self {
        Self {
            slot,
            session_id: id.to_owned(),
            resources: cfg.session_resources.clone(),
            transport: Arc::clone(transport),
            spawner: cfg.host_task_spawner.clone(),
            provider: cfg.provider.clone(),
            config: cfg.peri_config.clone(),
            route: cfg.model_transport_route.clone(),
        }
    }

    pub(crate) fn observe(&self, content: &MessageContent) {
        // Explicit replay routes only serve the user actions that were recorded. Automatic
        // naming is an unrecorded background model call, so replay cannot bind it; skipping it
        // keeps the turn deterministic. Manual `session/rename` and the existing-title
        // precedence in `generate` are unaffected.
        if self.route.is_some() {
            return;
        }
        if self.slot.stop.is_cancelled() {
            return;
        }
        let Some(mut seed) = self.slot.attempts.lock().offer(content) else {
            return;
        };
        let worker = self.clone();
        let shutdown = self.spawner.shutdown_token();
        let result = self.spawner.spawn(
            HostTaskOwnerKind::Session,
            HostTaskKind::SessionTitle,
            async move {
                loop {
                    let named = tokio::select! {
                        biased;
                        () = shutdown.cancelled() => return,
                        () = worker.slot.stop.cancelled() => return,
                        result = worker.generate(&seed) => result,
                    };
                    match worker.slot.attempts.lock().finish(named) {
                        Some(next) => seed = next,
                        None => return,
                    }
                }
            },
        );
        if result.is_err() {
            self.slot.attempts.lock().finish(true);
        }
    }

    async fn generate(&self, seed: &str) -> bool {
        match self.resources.load_session_meta(&self.session_id).await {
            Ok(meta) if meta.title.is_some() || meta.hidden => return true,
            Err(error) => {
                tracing::debug!(%error, session_id=%self.session_id, "title metadata unavailable");
                return false;
            }
            _ => {}
        }
        let mut provider = {
            let config = self.config.read();
            if peri_config::provider::has_configured_model_for_alias(&config, "haiku") {
                LlmProvider::from_config_for_alias(&config, "haiku")
            } else {
                None
            }
        }
        .unwrap_or_else(|| self.provider.read().clone());
        match &mut provider {
            LlmProvider::Anthropic { effort, .. }
            | LlmProvider::OpenAi { effort, .. }
            | LlmProvider::Responses { effort, .. } => *effort = None,
        }
        let model = provider.into_model_with_transport_route(self.route.clone());
        let mut request = title::request(seed);
        // The title is its own call; it must never continue the main model conversation.
        request.call_context = Some(peri_acp_types::model::ModelCallContext {
            owner: self.session_id.clone(),
            execution: uuid::Uuid::new_v4().to_string(),
            call: "session_title:0".into(),
            purpose: "session_title".into(),
            parent: None,
        });
        let cancel = self.slot.stop.child_token();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let result =
            peri_time::timeout(Duration::from_secs(15), model.complete(request, cancel)).await;
        let raw = match result {
            Ok(Ok(response))
                if response.stop_reason() == &peri_acp_types::model::StopReason::EndTurn =>
            {
                response.assistant_text()
            }
            Ok(Ok(_)) => None,
            Ok(Err(error)) => {
                tracing::debug!(%error, session_id=%self.session_id, "title model failed");
                None
            }
            Err(_) => {
                tracing::debug!(session_id=%self.session_id, "title model timed out");
                None
            }
        };
        let Some(name) = raw.as_deref().and_then(|s| title::parse(s, seed)) else {
            return false;
        };
        let _guard = self.slot.publication.lock().await;
        if self.slot.stop.is_cancelled() {
            return true;
        }
        match self
            .resources
            .set_title_if_absent(&self.session_id, &name)
            .await
        {
            Ok(true) => {
                notify::send_session_info_update_with_title(
                    self.transport.as_ref(),
                    &self.session_id,
                    Some(&name),
                )
                .await;
                true
            }
            Ok(false) => true,
            Err(error) => {
                tracing::warn!(%error, session_id=%self.session_id, "could not save session title");
                false
            }
        }
    }
}

pub(super) async fn rename(
    params: &Value,
    cfg: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
    slot: Option<&Arc<TitleSlot>>,
) -> Result<Value, AcpError> {
    let id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?
        .to_owned();
    let name = params
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(-32602, "missing title"))?;
    let _guard = match slot {
        Some(slot) => Some(slot.publication.lock().await),
        None => None,
    };
    cfg.session_resources
        .update_session_meta(
            &id,
            &SessionMetaPatch {
                title: Some(Some(name.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(super::workspace::resource_error)?;
    if let Some(slot) = slot {
        slot.cancel();
    }
    notify::send_session_info_update_with_title(transport.as_ref(), &id, Some(name)).await;
    Ok(json!({"sessionId": id, "title": name}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_clarification_is_bounded_and_a_good_title_freezes() {
        let mut a = Attempts::default();
        let text = |s: &str| MessageContent::Text(s.to_owned());
        assert!(a.offer(&text("继续")).is_none());
        assert!(a.offer(&text("排查历史记录")).is_some());
        assert!(a.offer(&text("具体是恢复后滚动卡顿")).is_none());
        let combined = a.finish(false).unwrap();
        assert!(combined.contains("排查历史记录") && combined.contains("恢复后滚动卡顿"));
        assert!(a.finish(false).is_none());
        assert!(a.offer(&text("另一个话题")).is_none());
        let mut a = Attempts::default();
        assert!(a.offer(&text("排查 TUI 滚动卡顿")).is_some());
        a.finish(true);
        assert!(a.offer(&text("继续检查 CPU")).is_none());
    }
}
