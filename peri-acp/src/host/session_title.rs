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
#[cfg(not(test))]
const MODEL_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const MODEL_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Clone, Copy)]
enum FailureClass {
    ModelError,
    Timeout,
    InvalidResponse,
    ParseRejected,
    Cancelled,
    Storage,
    MetadataUnavailable,
    SeedRejected,
    AttemptsExhausted,
    SpawnFailed,
    Shutdown,
}

impl FailureClass {
    fn as_str(self) -> &'static str {
        match self {
            Self::ModelError => "model_error",
            Self::Timeout => "timeout",
            Self::InvalidResponse => "invalid_response",
            Self::ParseRejected => "parse_rejected",
            Self::Cancelled => "cancelled",
            Self::Storage => "storage",
            Self::MetadataUnavailable => "metadata_unavailable",
            Self::SeedRejected => "seed_rejected",
            Self::AttemptsExhausted => "attempts_exhausted",
            Self::SpawnFailed => "spawn_failed",
            Self::Shutdown => "shutdown",
        }
    }
}

enum Offer {
    None,
    Llm(String),
    Fallback(FailureClass),
}

enum GenerateOutcome {
    Named,
    Skipped,
    Failed(FailureClass),
}

/// Only these bounded input excerpts live past delivery. Idle and named sessions have no task.
#[derive(Default)]
struct Attempts {
    used: u8,
    running: bool,
    previous: Option<String>,
    following: Option<String>,
    /// Deterministic title derived once from the first delivered user message.
    fallback: Option<String>,
    /// Set immediately when this slot's fallback commits; gates LLM upgrades and
    /// retry delivery of the fallback notification.
    fallback_written: Option<String>,
    /// Set after the fallback notification completed delivery; avoids duplicate retries.
    fallback_notified: bool,
    fallback_running: bool,
    title_committed: bool,
}

impl Attempts {
    fn offer(&mut self, content: &MessageContent) -> Offer {
        if self.fallback.is_none() {
            self.fallback = Some(title::fallback(content));
        }
        if self.used < MAX_ATTEMPTS {
            if let Some(text) = title::seed(content) {
                if self.previous.as_ref() != Some(&text) {
                    if self.running {
                        self.following = Some(text);
                        return Offer::None;
                    }
                    return Offer::Llm(self.start(text));
                }
                return Offer::None;
            }
        }
        if self.running || self.fallback_running {
            return Offer::None;
        }
        if self.title_committed || self.fallback_written.as_deref() == self.fallback.as_deref() {
            return Offer::None;
        }
        self.fallback_running = true;
        let reason = if self.used >= MAX_ATTEMPTS {
            FailureClass::AttemptsExhausted
        } else {
            FailureClass::SeedRejected
        };
        Offer::Fallback(reason)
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
            if named {
                self.title_committed = true;
            }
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
    #[cfg(test)]
    test_hooks: Mutex<Option<Arc<TitleTestHooks>>>,
}

#[cfg(test)]
pub(super) struct TitleTestHooks {
    /// Pauses after the fallback commit is recorded and before its update is sent.
    pub(super) fallback_committed: tokio::sync::Notify,
    pub(super) release_fallback: tokio::sync::Notify,
    pub(super) generate_started: tokio::sync::Notify,
    pub(super) generate_checked: tokio::sync::Notify,
    /// Opt-in gate before the fallback write starts (for shutdown-cancellation tests).
    pub(super) pause_fallback_write: std::sync::atomic::AtomicBool,
    pub(super) fallback_write_entered: tokio::sync::Notify,
    pub(super) fallback_write_release: tokio::sync::Notify,
}

#[cfg(test)]
impl Default for TitleTestHooks {
    fn default() -> Self {
        Self {
            fallback_committed: tokio::sync::Notify::new(),
            release_fallback: tokio::sync::Notify::new(),
            generate_started: tokio::sync::Notify::new(),
            generate_checked: tokio::sync::Notify::new(),
            pause_fallback_write: std::sync::atomic::AtomicBool::new(false),
            fallback_write_entered: tokio::sync::Notify::new(),
            fallback_write_release: tokio::sync::Notify::new(),
        }
    }
}

impl TitleSlot {
    pub(super) fn cancel(&self) {
        self.stop.cancel();
        self.attempts.lock().finish(true);
    }

    #[cfg(test)]
    pub(super) fn install_test_hooks(&self) -> Arc<TitleTestHooks> {
        let hooks = Arc::new(TitleTestHooks::default());
        *self.test_hooks.lock() = Some(Arc::clone(&hooks));
        hooks
    }

    #[cfg(test)]
    fn test_hooks(&self) -> Option<Arc<TitleTestHooks>> {
        self.test_hooks.lock().clone()
    }
}

/// Resets the fallback-running flag even when the worker is aborted or cancelled.
struct FallbackGuard(Arc<TitleSlot>);

impl Drop for FallbackGuard {
    fn drop(&mut self) {
        self.0.attempts.lock().fallback_running = false;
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
    /// 会话准入时冻结的 MetaHarness 自动标题策略；关闭后 `observe` 不排队、不 spawn。
    enabled: bool,
}

impl SessionTitle {
    pub(crate) fn new(
        slot: Arc<TitleSlot>,
        id: &str,
        cfg: &AcpServerConfig,
        transport: &Arc<dyn AcpTransport>,
        enabled: bool,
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
            enabled,
        }
    }

    pub(crate) fn observe(&self, content: &MessageContent) {
        if !self.enabled {
            return;
        }
        if self.slot.stop.is_cancelled() {
            return;
        }
        let offer = self.slot.attempts.lock().offer(content);
        match offer {
            Offer::None => {}
            Offer::Llm(seed) => self.spawn_attempt(seed),
            Offer::Fallback(reason) => self.spawn_fallback(reason),
        }
    }

    fn spawn_attempt(&self, mut seed: String) {
        let worker = self.clone();
        let shutdown = self.spawner.shutdown_token();
        let result = self.spawner.spawn(
            HostTaskOwnerKind::Session,
            HostTaskKind::SessionTitle,
            async move {
                loop {
                    let outcome = tokio::select! {
                        biased;
                        () = shutdown.cancelled() => {
                            let attempt = worker.slot.attempts.lock().used;
                            tracing::info!(
                                session_id = %worker.session_id,
                                attempt,
                                failure = FailureClass::Shutdown.as_str(),
                                "session title task stopped during shutdown"
                            );
                            return;
                        }
                        () = worker.slot.stop.cancelled() => {
                            let attempt = worker.slot.attempts.lock().used;
                            worker
                                .persist_fallback(&shutdown, FailureClass::Cancelled, attempt)
                                .await;
                            return;
                        }
                        outcome = worker.generate(&seed) => outcome,
                    };
                    let named = match outcome {
                        GenerateOutcome::Named | GenerateOutcome::Skipped => true,
                        GenerateOutcome::Failed(class) => {
                            let attempt = worker.slot.attempts.lock().used;
                            tracing::warn!(
                                session_id = %worker.session_id,
                                attempt,
                                failure = class.as_str(),
                                "session title generation failed"
                            );
                            worker.persist_fallback(&shutdown, class, attempt).await;
                            false
                        }
                    };
                    match worker.slot.attempts.lock().finish(named) {
                        Some(next) => seed = next,
                        None => return,
                    }
                }
            },
        );
        if result.is_err() {
            let attempt = self.slot.attempts.lock().used;
            self.slot.attempts.lock().finish(true);
            tracing::warn!(
                session_id = %self.session_id,
                attempt,
                failure = FailureClass::SpawnFailed.as_str(),
                "session title task failed to start"
            );
        }
    }

    fn spawn_fallback(&self, reason: FailureClass) {
        let worker = self.clone();
        let shutdown = self.spawner.shutdown_token();
        let attempt = self.slot.attempts.lock().used;
        let result = self.spawner.spawn(
            HostTaskOwnerKind::Session,
            HostTaskKind::SessionTitle,
            async move {
                let _guard = FallbackGuard(Arc::clone(&worker.slot));
                if shutdown.is_cancelled() {
                    tracing::info!(
                        session_id = %worker.session_id,
                        attempt,
                        failure = FailureClass::Shutdown.as_str(),
                        "session title task stopped during shutdown"
                    );
                    return;
                }
                // Once persistence starts, finish it instead of racing shutdown/stop:
                // dropping a storage mutation mid-flight marks the session's pending
                // writes as uncertain and blocks close settlement.
                worker.write_fallback(reason, attempt).await;
            },
        );
        if result.is_err() {
            self.slot.attempts.lock().fallback_running = false;
            tracing::warn!(
                session_id = %self.session_id,
                attempt,
                failure = FailureClass::SpawnFailed.as_str(),
                "session title fallback task failed to start"
            );
        }
    }

    /// Persists the deterministic fallback without cancelling an in-flight write.
    /// A manual `session/rename` holds `publication` across its write and cancellation,
    /// so this writer observes the manual title and exits without writing once it
    /// acquires the same lock.
    async fn persist_fallback(
        &self,
        shutdown: &CancellationToken,
        reason: FailureClass,
        attempt: u8,
    ) {
        if shutdown.is_cancelled() {
            tracing::info!(
                session_id = %self.session_id,
                attempt,
                failure = FailureClass::Shutdown.as_str(),
                "session title fallback skipped during shutdown"
            );
            return;
        }
        self.write_fallback(reason, attempt).await;
    }

    /// Commits the deterministic fallback, or republishes a fallback this slot already
    /// committed if a cancellation interrupted its earlier notification.
    async fn write_fallback(&self, reason: FailureClass, attempt: u8) {
        #[cfg(test)]
        if let Some(hooks) = self.slot.test_hooks() {
            if hooks
                .pause_fallback_write
                .load(std::sync::atomic::Ordering::Acquire)
            {
                hooks.fallback_write_entered.notify_one();
                hooks.fallback_write_release.notified().await;
            }
        }
        let Some(fallback) = self.slot.attempts.lock().fallback.clone() else {
            return;
        };
        let _guard = self.slot.publication.lock().await;
        let meta = match self.resources.load_session_meta(&self.session_id).await {
            Ok(meta) => meta,
            Err(_) => {
                tracing::warn!(
                    session_id = %self.session_id,
                    attempt,
                    failure = FailureClass::MetadataUnavailable.as_str(),
                    "session title fallback skipped"
                );
                return;
            }
        };
        if meta.hidden {
            return;
        }
        if let Some(title) = meta.title.as_deref() {
            let already_handled = {
                let attempts = self.slot.attempts.lock();
                attempts.fallback_written.as_deref() != Some(title) || attempts.fallback_notified
            };
            if already_handled {
                return;
            }
            let delivered = notify::send_session_info_update_with_title(
                self.transport.as_ref(),
                &self.session_id,
                Some(title),
            )
            .await;
            if delivered {
                self.slot.attempts.lock().fallback_notified = true;
            }
            tracing::info!(
                session_id = %self.session_id,
                attempt,
                failure = reason.as_str(),
                "session title fallback saved"
            );
            return;
        }
        match self
            .resources
            .set_title_if_absent(&self.session_id, &fallback)
            .await
        {
            Ok(true) => {
                self.slot.attempts.lock().fallback_written = Some(fallback.clone());
                #[cfg(test)]
                if let Some(hooks) = self.slot.test_hooks() {
                    hooks.fallback_committed.notify_one();
                    hooks.release_fallback.notified().await;
                }
                let delivered = notify::send_session_info_update_with_title(
                    self.transport.as_ref(),
                    &self.session_id,
                    Some(&fallback),
                )
                .await;
                if delivered {
                    self.slot.attempts.lock().fallback_notified = true;
                }
                tracing::info!(
                    session_id = %self.session_id,
                    attempt,
                    failure = reason.as_str(),
                    "session title fallback saved"
                );
            }
            Ok(false) => {}
            Err(_) => {
                tracing::warn!(
                    session_id = %self.session_id,
                    attempt,
                    failure = FailureClass::Storage.as_str(),
                    "session title fallback failed"
                );
            }
        }
    }

    async fn generate(&self, seed: &str) -> GenerateOutcome {
        #[cfg(test)]
        if let Some(hooks) = self.slot.test_hooks() {
            hooks.generate_started.notify_one();
        }
        {
            // The decision must share publication with fallback/rename writes so a
            // committed fallback is observed together with its fallback_written marker.
            // The lock never spans the model request.
            let _guard = self.slot.publication.lock().await;
            let meta = match self.resources.load_session_meta(&self.session_id).await {
                Ok(meta) => meta,
                Err(_) => return GenerateOutcome::Failed(FailureClass::MetadataUnavailable),
            };
            if meta.hidden {
                return GenerateOutcome::Skipped;
            }
            if let Some(title) = meta.title.as_deref() {
                let replaceable =
                    self.slot.attempts.lock().fallback_written.as_deref() == Some(title);
                if !replaceable {
                    return GenerateOutcome::Skipped;
                }
            }
        }
        #[cfg(test)]
        if let Some(hooks) = self.slot.test_hooks() {
            hooks.generate_checked.notify_one();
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
        let result = peri_time::timeout(MODEL_TIMEOUT, model.complete(request, cancel)).await;
        let raw = match result {
            Ok(Ok(response))
                if response.stop_reason() == &peri_acp_types::model::StopReason::EndTurn =>
            {
                response.assistant_text()
            }
            Ok(Ok(_)) => return GenerateOutcome::Failed(FailureClass::InvalidResponse),
            Ok(Err(error)) if error.is_cancelled() => {
                return GenerateOutcome::Failed(FailureClass::Cancelled);
            }
            Ok(Err(_)) => return GenerateOutcome::Failed(FailureClass::ModelError),
            Err(_) => return GenerateOutcome::Failed(FailureClass::Timeout),
        };
        let Some(name) = raw.as_deref().and_then(|s| title::parse(s, seed)) else {
            return GenerateOutcome::Failed(FailureClass::ParseRejected);
        };
        self.commit_generated(&name).await
    }

    async fn commit_generated(&self, name: &str) -> GenerateOutcome {
        let _guard = self.slot.publication.lock().await;
        if self.slot.stop.is_cancelled() {
            return GenerateOutcome::Failed(FailureClass::Cancelled);
        }
        let fallback = self.slot.attempts.lock().fallback_written.clone();
        let result = match fallback.as_deref() {
            Some(expected) => {
                self.resources
                    .replace_title_if_equal(&self.session_id, expected, name)
                    .await
            }
            None => {
                self.resources
                    .set_title_if_absent(&self.session_id, name)
                    .await
            }
        };
        match result {
            Ok(true) => {
                let _ = notify::send_session_info_update_with_title(
                    self.transport.as_ref(),
                    &self.session_id,
                    Some(name),
                )
                .await;
                GenerateOutcome::Named
            }
            Ok(false) => GenerateOutcome::Skipped,
            Err(_) => GenerateOutcome::Failed(FailureClass::Storage),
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
    let _ = notify::send_session_info_update_with_title(transport.as_ref(), &id, Some(name)).await;
    Ok(json!({"sessionId": id, "title": name}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_clarification_is_bounded_and_a_good_title_freezes() {
        let mut a = Attempts::default();
        let text = |s: &str| MessageContent::Text(s.to_owned());
        assert!(matches!(
            a.offer(&text("继续")),
            Offer::Fallback(FailureClass::SeedRejected)
        ));
        a.fallback_running = false;
        assert!(matches!(a.offer(&text("排查历史记录")), Offer::Llm(_)));
        assert!(matches!(a.offer(&text("排查历史记录")), Offer::None));
        assert!(matches!(
            a.offer(&text("具体是恢复后滚动卡顿")),
            Offer::None
        ));
        a.fallback_written = a.fallback.clone();
        let combined = a.finish(false).unwrap();
        assert!(combined.contains("排查历史记录") && combined.contains("恢复后滚动卡顿"));
        assert!(a.finish(false).is_none());
        assert!(matches!(a.offer(&text("另一个话题")), Offer::None));
        let mut a = Attempts::default();
        assert!(matches!(a.offer(&text("排查 TUI 滚动卡顿")), Offer::Llm(_)));
        a.finish(true);
        assert!(matches!(a.offer(&text("继续检查 CPU")), Offer::None));
    }

    #[test]
    fn seed_rejection_schedules_one_fallback_and_keeps_first_message_text() {
        let mut a = Attempts::default();
        let text = |s: &str| MessageContent::Text(s.to_owned());
        assert!(matches!(
            a.offer(&text("hello")),
            Offer::Fallback(FailureClass::SeedRejected)
        ));
        assert_eq!(a.fallback.as_deref(), Some("hello"));
        assert!(matches!(a.offer(&text("hello")), Offer::None));
        a.fallback_running = false;
        a.fallback_written = Some("hello".into());
        assert!(matches!(a.offer(&text("hello")), Offer::None));
    }
}
