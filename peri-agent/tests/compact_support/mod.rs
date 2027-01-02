//! Drive the public Compact stage with a real session and a gated summary model.
//! Only the model response is controlled. Selection, validation and publication
//! use the same implementation as a normal Loop.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use peri_agent::agent::compact_v2::CompactConfig;
use peri_agent::agent::stages::compact::{run_compact, PendingCompact};
use peri_agent::agent::stages::{CompactInput, StageContext};
use peri_agent::agent::token::ContextBudget;
use peri_agent::error::AgentResult;
use peri_agent::session::{FrozenContext, Session};
use peri_model::{
    Model, ModelCapabilities, ModelMessage, ModelRequest, ModelResponse, ModelResult, ModelStream,
    StopReason,
};
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Worker {
    calls: AtomicUsize,
    entered: Notify,
    release: Notify,
}

#[async_trait::async_trait]
impl Model for Worker {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    async fn stream(&self, _: ModelRequest, _: CancellationToken) -> ModelResult<ModelStream> {
        unreachable!("the summary executor must use complete")
    }

    async fn complete(&self, _: ModelRequest, _: CancellationToken) -> ModelResult<ModelResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.release.notified().await;
        ModelResponse::try_new(
            ModelMessage::assistant_text("<summary>RESULT: the earlier task finished.</summary>"),
            StopReason::EndTurn,
            None,
            None,
        )
    }
}

pub struct Scenario {
    pub session: Arc<Session>,
    pending: Arc<PendingCompact>,
    worker: Arc<Worker>,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            session: Session::new(Arc::from("."), FrozenContext::builder().build(), None),
            pending: Arc::default(),
            worker: Arc::default(),
        }
    }
}

impl Scenario {
    pub fn attempt(&self, window: u32) -> StageContext {
        StageContext::builder(
            self.session.start_attempt(),
            self.session.transcript(),
            self.session.queue().clone(),
        )
        .with_context_budget(ContextBudget::new(window))
        .with_compact_config(CompactConfig {
            async_compact_threshold: 0.1,
            ..Default::default()
        })
        .with_compact_llm(self.worker.clone())
        .with_pending_compact(self.pending.clone())
        .build()
    }

    pub fn calls(&self) -> usize {
        self.worker.calls.load(Ordering::SeqCst)
    }

    pub async fn wait_for_worker(&self) {
        timeout(TIMEOUT, self.worker.entered.notified())
            .await
            .expect("the selected history should reach the summary worker");
        assert!(self.pending.is_running());
        assert_eq!(self.calls(), 1);
    }

    pub async fn finish(&self) {
        self.worker.release.notify_one();
        timeout(TIMEOUT, async {
            while self.pending.is_running() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("summary worker did not finish");
        assert_eq!(self.calls(), 1);
    }
}

pub async fn step(ctx: &StageContext) -> AgentResult<bool> {
    timeout(
        TIMEOUT,
        run_compact(CompactInput {
            context: ctx.clone(),
            has_tool_calls: false,
        }),
    )
    .await
    .expect("Compact cannot synchronously await the paused model")
    .map(|result| result.compacted)
}
