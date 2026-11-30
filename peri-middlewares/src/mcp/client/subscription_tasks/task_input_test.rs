//! `tasks/update` answering: prompt once per key, retry uploads verbatim,
//! never re-prompt after a server rejection.
#![allow(deprecated)]

use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::interaction::ElicitationDecision;
use peri_acp_types::interaction::InteractionContext;
use peri_acp_types::interaction::InteractionResponse;
use peri_acp_types::interaction::TaskInteractionRef;
use peri_acp_types::interaction::TrustedInteractionOwner;
use peri_acp_types::interaction::UserInteractionBroker;
use rmcp::model::ElicitRequest;
use rmcp::model::ElicitRequestParams;
use rmcp::model::ElicitationSchema;
use rmcp::model::ErrorData;
use rmcp::model::InputRequest;
use rmcp::model::InputRequests;
use rmcp::model::ListRootsRequest;
use rmcp::model::ServerCapabilities;
use rmcp::model::ServerConfig;
use rmcp::model::UpdateTaskParams;
use rmcp::service::RequestContext;
use rmcp::service::RoleServer;
use rmcp::ServerHandler;
use tokio_util::sync::CancellationToken;

use super::TaskInputState;
use super::TaskInteraction;
use crate::mcp::client::output_store::tests::Wire;
use crate::mcp::client::InteractionRoute;

/// One `tasks/update` server with switchable failure modes.
struct InputServer {
    state: Arc<InputState>,
}

#[derive(Default)]
struct InputState {
    updates: Mutex<Vec<UpdateTaskParams>>,
    reject_as_invalid_params: AtomicBool,
    fail_at_transport: AtomicBool,
}

impl InputServer {
    fn new(state: Arc<InputState>) -> Self {
        Self { state }
    }
}

impl ServerHandler for InputServer {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::default();
        config.capabilities = ServerCapabilities::builder().enable_tasks().build();
        config
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        if self.state.fail_at_transport.load(Ordering::SeqCst) {
            return Err(ErrorData::internal_error("transient upload failure", None));
        }
        if self.state.reject_as_invalid_params.load(Ordering::SeqCst) {
            return Err(ErrorData::invalid_params("unknown input request", None));
        }
        self.state.updates.lock().push(request);
        Ok(())
    }
}

/// Answers every elicitation with the same accepted content.
///
/// Task answers must use the task-scoped entry: `request` would lose the task
/// identity and could not route after the initiating turn ends.
struct AnswerBroker {
    prompts: AtomicUsize,
}

#[async_trait]
impl UserInteractionBroker for AnswerBroker {
    async fn request(
        &self,
        _owner: TrustedInteractionOwner,
        _context: InteractionContext,
    ) -> InteractionResponse {
        panic!("task elicitation must use request_task, not request");
    }

    async fn request_task(
        &self,
        _owner: TrustedInteractionOwner,
        context: InteractionContext,
        task_ref: TaskInteractionRef,
    ) -> InteractionResponse {
        assert!(matches!(context, InteractionContext::Elicitation { .. }));
        assert_eq!(task_ref.session_id(), "session-1");
        assert_eq!(task_ref.task_id(), "task-1");
        self.prompts.fetch_add(1, Ordering::SeqCst);
        InteractionResponse::Elicitation(ElicitationDecision::Accept {
            content: serde_json::json!({ "approve": true }),
        })
    }
}

fn interaction(broker: Arc<AnswerBroker>) -> TaskInteraction {
    let route = InteractionRoute {
        server: "srv".to_owned(),
        tool: "tool".to_owned(),
        owner: TrustedInteractionOwner::host("peri/test", 1),
        broker: broker as Arc<dyn UserInteractionBroker>,
        cancellation: CancellationToken::new(),
        task: None,
    };
    TaskInteraction::from_route(&route, TaskInteractionRef::new("session-1", "task-1"))
}

fn elicitation_requests(keys: &[&str]) -> InputRequests {
    let mut requests = InputRequests::new();
    for key in keys {
        requests.insert(
            (*key).to_owned(),
            InputRequest::Elicitation(ElicitRequest::new(
                ElicitRequestParams::FormElicitationParams {
                    meta: None,
                    message: format!("answer {key}"),
                    requested_schema: ElicitationSchema::builder()
                        .required_bool("approve")
                        .build()
                        .expect("schema"),
                },
            )),
        );
    }
    requests
}

fn broker() -> Arc<AnswerBroker> {
    Arc::new(AnswerBroker {
        prompts: AtomicUsize::new(0),
    })
}

#[tokio::test]
async fn answers_each_outstanding_key_once_and_uploads_the_batch() {
    let state = Arc::new(InputState::default());
    let wire = Wire::connect(InputServer::new(Arc::clone(&state))).await;
    let broker = broker();
    let interaction = interaction(Arc::clone(&broker));
    let requests = elicitation_requests(&["a", "b"]);
    let mut task_state = TaskInputState::default();

    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert_eq!(outcome, None);
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 2);
    {
        let updates = state.updates.lock();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].task_id, "task-1");
        assert_eq!(
            updates[0]
                .input_responses
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["a".to_owned(), "b".to_owned()]
        );
    }

    // The server still reports the same outstanding requests; the client must
    // not prompt again nor re-send an accepted batch.
    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert_eq!(outcome, None);
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 2);
    assert_eq!(state.updates.lock().len(), 1);

    wire.close().await;
}

#[tokio::test]
async fn transport_failure_keeps_the_batch_for_a_verbatim_retry() {
    let state = Arc::new(InputState::default());
    state.fail_at_transport.store(true, Ordering::SeqCst);
    let wire = Wire::connect(InputServer::new(Arc::clone(&state))).await;
    let broker = broker();
    let interaction = interaction(Arc::clone(&broker));
    let requests = elicitation_requests(&["a"]);
    let mut task_state = TaskInputState::default();

    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert!(
        matches!(&outcome, Some(reason) if reason.contains("retrying")),
        "{outcome:?}"
    );
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 1);
    assert!(state.updates.lock().is_empty());

    state.fail_at_transport.store(false, Ordering::SeqCst);
    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert_eq!(outcome, None);
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 1);
    {
        let updates = state.updates.lock();
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0].input_responses.get("a"),
            Some(&serde_json::json!({
                "action": "accept",
                "content": { "approve": true },
            }))
        );
    }

    wire.close().await;
}

#[tokio::test]
async fn unsupported_request_kind_does_not_block_outstanding_answers() {
    let state = Arc::new(InputState::default());
    let wire = Wire::connect(InputServer::new(Arc::clone(&state))).await;
    let broker = broker();
    let interaction = interaction(Arc::clone(&broker));
    let mut requests = elicitation_requests(&["b"]);
    // Sorted before "b": the unsupported key is seen first, and the elicitation
    // answer collected afterwards must still be uploaded in the same round.
    requests.insert(
        "a-roots".to_owned(),
        InputRequest::ListRoots(ListRootsRequest::default()),
    );
    let mut task_state = TaskInputState::default();

    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert!(
        matches!(&outcome, Some(reason) if reason.contains("sampling/roots")),
        "{outcome:?}"
    );
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 1);
    {
        let updates = state.updates.lock();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].input_responses.len(), 1);
        assert!(updates[0].input_responses.contains_key("b"));
    }

    // The unsupported key stays outstanding but only warns once; nothing is
    // re-prompted or re-sent.
    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert_eq!(outcome, None);
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 1);
    assert_eq!(state.updates.lock().len(), 1);

    wire.close().await;
}

#[tokio::test]
async fn withdrawn_prompt_never_answers_or_uploads() {
    let state = Arc::new(InputState::default());
    let wire = Wire::connect(InputServer::new(Arc::clone(&state))).await;
    let broker = broker();
    let interaction = interaction(Arc::clone(&broker));
    let requests = elicitation_requests(&["a"]);
    let mut task_state = TaskInputState::default();

    // The observer cancels the prompt when the task settles or is abandoned.
    interaction.cancel_prompt();
    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert_eq!(outcome, None);
    assert_eq!(
        broker.prompts.load(Ordering::SeqCst),
        0,
        "a withdrawn prompt must not reach the user"
    );
    assert!(
        state.updates.lock().is_empty(),
        "a withdrawn prompt must not upload an answer"
    );

    wire.close().await;
}

#[test]
fn pending_work_covers_new_keys_and_unaccepted_uploads() {
    let requests = elicitation_requests(&["a"]);
    let mut state = TaskInputState::default();
    assert!(state.has_pending_work(&requests));
    state.answered.insert("a".to_owned());
    assert!(!state.has_pending_work(&requests));
    state
        .pending_upload
        .insert("a".to_owned(), serde_json::json!({ "action": "accept" }));
    assert!(
        state.has_pending_work(&requests),
        "a retryable upload keeps the round alive"
    );
}

#[tokio::test]
async fn server_rejection_drops_the_batch_without_reprompting() {
    let state = Arc::new(InputState::default());
    state.reject_as_invalid_params.store(true, Ordering::SeqCst);
    let wire = Wire::connect(InputServer::new(Arc::clone(&state))).await;
    let broker = broker();
    let interaction = interaction(Arc::clone(&broker));
    let requests = elicitation_requests(&["a"]);
    let mut task_state = TaskInputState::default();

    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert!(
        matches!(&outcome, Some(reason) if reason.contains("rejected")),
        "{outcome:?}"
    );
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 1);
    assert!(state.updates.lock().is_empty());

    // The key stays answered: the same outstanding request is not re-prompted
    // and the rejected batch is not re-sent.
    let outcome = interaction
        .answer(
            wire.client.peer(),
            "task-1",
            None,
            &requests,
            &mut task_state,
        )
        .await;
    assert_eq!(outcome, None);
    assert_eq!(broker.prompts.load(Ordering::SeqCst), 1);
    assert!(state.updates.lock().is_empty());

    wire.close().await;
}
