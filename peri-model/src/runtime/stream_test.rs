use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use futures::{stream, StreamExt};
use tokio::sync::Notify;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::SseCompletionDecoder;
use super::SseDecoder;
use super::SseDecoderFactory;
use crate::transport::HttpBody;
use crate::transport::HttpRequest;
use crate::transport::HttpResponse;
use crate::transport::HttpTransport;
use crate::transport::SseEvent;
use crate::ModelError;
use crate::ModelResult;
use crate::ModelRuntimeConfig;
use crate::ModelStreamEvent;
use crate::RetryConfig;
use crate::RetryObservation;
use crate::TransportErrorKind;

#[derive(Clone)]
enum Response {
    Ready {
        status: u16,
        chunks: Vec<ModelResult<Vec<u8>>>,
    },
    PendingConnect {
        started: Option<Arc<Notify>>,
        cancelled: Option<Arc<Notify>>,
    },
    PendingBody {
        started: Option<Arc<Notify>>,
        cancelled: Option<Arc<Notify>>,
    },
    ChunksThenPending {
        chunks: Vec<Vec<u8>>,
        waiting: Arc<Notify>,
        dropped: Arc<Notify>,
    },
}

struct FakeTransport {
    responses: Mutex<VecDeque<Response>>,
    calls: AtomicUsize,
}

struct NotifyOnDrop(Option<Arc<Notify>>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        if let Some(notify) = self.0.as_ref() {
            notify.notify_one();
        }
    }
}

impl FakeTransport {
    fn new(responses: Vec<Response>) -> Self {
        Self {
            responses: Mutex::new(VecDeque::from(responses)),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl HttpTransport for FakeTransport {
    async fn send(
        &self,
        _request: HttpRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<HttpResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let response = self.responses.lock().expect("response lock").pop_front();
        match response {
            Some(Response::Ready { status, chunks }) => Ok(HttpResponse::new(
                status,
                Some("request_123".into()),
                Box::pin(stream::iter(chunks)),
                cancellation,
            )),
            Some(Response::PendingConnect { started, cancelled }) => {
                let _cancelled = NotifyOnDrop(cancelled);
                if let Some(started) = started {
                    started.notify_one();
                }
                cancellation.cancelled().await;
                Err(ModelError::cancelled())
            }
            Some(Response::PendingBody { started, cancelled }) => {
                let cancellation_for_body = cancellation.clone();
                let cancelled = NotifyOnDrop(cancelled);
                let body: HttpBody = Box::pin(stream::poll_fn(move |_| {
                    let _ = &cancelled;
                    if let Some(started) = started.as_ref() {
                        started.notify_one();
                    }
                    if cancellation_for_body.is_cancelled() {
                        return Poll::Ready(None);
                    }
                    Poll::Pending
                }));
                Ok(HttpResponse::new(200, None, body, cancellation))
            }
            Some(Response::ChunksThenPending {
                chunks,
                waiting,
                dropped,
            }) => {
                let dropped = NotifyOnDrop(Some(dropped));
                let tail = stream::poll_fn(move |_| {
                    let _ = &dropped;
                    waiting.notify_one();
                    Poll::Pending
                });
                let body = stream::iter(chunks.into_iter().map(Ok)).chain(tail);
                Ok(HttpResponse::new(200, None, Box::pin(body), cancellation))
            }
            None => Err(ModelError::transport(
                TransportErrorKind::Other,
                None::<&str>,
            )),
        }
    }
}

fn request() -> ModelResult<HttpRequest> {
    Ok(HttpRequest::new(reqwest::Request::new(
        reqwest::Method::GET,
        "https://example.test/stream".parse().expect("URL"),
    )))
}

fn decoder() -> SseDecoder {
    Arc::new(|event: SseEvent, _header_request_id: Option<String>| {
        if event.data == "retry" {
            return Err(ModelError::transport(
                TransportErrorKind::Connection,
                Some("fake"),
            ));
        }
        Ok(vec![ModelStreamEvent::TextDelta { text: event.data }])
    })
}

fn completion_decoder() -> SseCompletionDecoder {
    Arc::new(|| Ok(Vec::new()))
}

fn decoders() -> SseDecoderFactory {
    Arc::new(|| (decoder(), completion_decoder()))
}

fn config() -> RetryConfig {
    RetryConfig::default()
        .with_max_attempts(2)
        .with_base_delay(Duration::ZERO)
        .with_jitter(false)
}

fn provider_model(anthropic: bool, transport: Arc<FakeTransport>) -> Box<dyn crate::Model> {
    let runtime = ModelRuntimeConfig::default().with_retry(config());
    let endpoint = "https://example.test/v1/".parse().unwrap();
    if anthropic {
        Box::new(crate::AnthropicModel::with_transport(
            crate::AnthropicConfig::new(endpoint, "key", "test").with_runtime(runtime),
            transport,
        ))
    } else {
        Box::new(crate::OpenAiModel::with_transport(
            crate::OpenAiConfig::new(endpoint, "key", "test").with_runtime(runtime),
            transport,
        ))
    }
}

fn sse(body: &str) -> Response {
    Response::Ready {
        status: 200,
        chunks: vec![Ok(body.as_bytes().to_vec())],
    }
}

const ANTHROPIC_TEXT: &str = concat!(
    "event: message_start\ndata: {\"message\":{\"id\":\"m\"}}\n\n",
    "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\"}}\n\n",
    "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
);
const CHAT_TEXT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";

#[tokio::test]
async fn sse_hard_quota_stops_before_or_after_visible_output() {
    let request = crate::ModelRequest::new(vec![crate::ModelMessage::user_text("go")]);
    let cases = [
        (false, CHAT_TEXT, "data: {\"error\":{\"code\":\"insufficient_quota\",\"message\":\"plan exhausted\"}}\n\n"),
        (false, CHAT_TEXT, "data: {\"error\":{\"code\":\"rate_limit_exceeded\",\"type\":\"insufficient_quota\",\"message\":\"plan exhausted\"}}\n\n"),
        (true, ANTHROPIC_TEXT, "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"usage_limit_exceeded\",\"message\":\"plan exhausted\"}}\n\n"),
        (true, ANTHROPIC_TEXT, "data: {\"error\":{\"code\":\"billing_hard_limit_reached\",\"message\":\"plan exhausted\"}}\n\n"),
    ];
    for (anthropic, text, error_frame) in cases {
        let transport = Arc::new(FakeTransport::new(vec![sse(error_frame)]));
        let error = provider_model(anthropic, transport.clone())
            .complete(request.clone(), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(transport.calls(), 1);
        assert!(error.is_terminal_provider_failure());
        assert!(error
            .diagnostic()
            .message()
            .unwrap()
            .contains("plan exhausted"));

        let transport = Arc::new(FakeTransport::new(vec![sse(&format!(
            "{text}{error_frame}"
        ))]));
        let events = provider_model(anthropic, transport.clone())
            .stream(request.clone(), CancellationToken::new())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(transport.calls(), 1);
        assert!(events.iter().any(|event| matches!(event,
            Ok(ModelStreamEvent::TextDelta { text }) if text == "partial")));
        assert!(matches!(events.last(),
            Some(Ok(ModelStreamEvent::Interrupted { error, .. }))
                if error.is_terminal_provider_failure()
                && error.diagnostic().body().unwrap().contains("plan exhausted")));
    }
}

#[tokio::test]
async fn chat_stream_cannot_extend_a_finished_choice_or_mix_tool_call_fragments() {
    use serde_json::json;

    let stopped = json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]});
    let truncated = json!({"choices":[{"delta":{"content":"partial"},"finish_reason":"length"}]});
    let call = |id: &str, index: u64, arguments: &str, reason: Option<&str>| {
        json!({"id":id,"choices":[{"index":index,"finish_reason":reason,"delta":{
            "tool_calls":[{"index":0,"id":"call","function":{"name":"Write","arguments":arguments}}]
        }}]})
    };
    let partial = call("first", 0, "{", None);
    for (first, second) in [
        (stopped, call("first", 0, "{}", None)),
        (truncated, json!({"choices":[{"finish_reason":"stop"}]})),
        (
            call("first", 0, "{", Some("tool_calls")),
            call("first", 0, "}", None),
        ),
        (partial.clone(), call("other", 0, "}", Some("tool_calls"))),
        (partial, call("first", 1, "}", Some("tool_calls"))),
    ] {
        let transport = Arc::new(FakeTransport::new(vec![sse(&format!(
            "data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n"
        ))]));
        let events = provider_model(false, transport.clone())
            .stream(
                crate::ModelRequest::new(vec![crate::ModelMessage::user_text("go")]),
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(transport.calls(), 1);
        assert!(
            matches!(
                events.as_slice(),
                [Ok(ModelStreamEvent::TextDelta { .. } | ModelStreamEvent::ToolCallDelta { .. }),
                 Ok(ModelStreamEvent::Interrupted { error, .. })] if error.is_terminal_provider_failure()
            ),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn transient_sse_errors_still_retry_before_visible_output() {
    let anthropic_stop = concat!(
        "event: content_block_stop\ndata: {\"index\":0}\n\n",
        "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        "event: message_stop\ndata: {}\n\n",
    );
    let chat_stop = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let cases = [
        (false, CHAT_TEXT, chat_stop, "data: {\"error\":{\"code\":\"rate_limit_exceeded\"}}\n\n"),
        (true, ANTHROPIC_TEXT, anthropic_stop, "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n"),
    ];
    for (anthropic, text, stop, error_frame) in cases {
        let transport = Arc::new(FakeTransport::new(vec![
            sse(error_frame),
            sse(&format!("{text}{stop}")),
        ]));
        let response = provider_model(anthropic, transport.clone())
            .complete(
                crate::ModelRequest::new(vec![crate::ModelMessage::user_text("go")]),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(transport.calls(), 2);
        assert_eq!(response.stop_reason(), &crate::StopReason::EndTurn);
    }
}

fn stream_for(
    transport: Arc<FakeTransport>,
    cancellation: CancellationToken,
    config: RetryConfig,
) -> crate::ModelStream {
    super::retrying_http_sse_stream(
        config,
        cancellation,
        None,
        transport,
        Arc::new(request),
        Arc::<str>::from("fake"),
        decoders(),
    )
}

#[tokio::test]
async fn abort_cancels_only_model_stream_child() {
    let parent = CancellationToken::new();
    let mut stream = Box::pin(crate::ModelStream::with_parent_cancellation(
        stream::pending::<ModelResult<ModelStreamEvent>>(),
        parent.clone(),
    ));
    stream.abort();
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("abort must wake pending consumer")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert!(!parent.is_cancelled());
}

#[tokio::test]
async fn external_cancellation_wakes_pending_stream() {
    let parent = CancellationToken::new();
    let mut stream = Box::pin(crate::ModelStream::with_parent_cancellation(
        stream::pending::<ModelResult<ModelStreamEvent>>(),
        parent.clone(),
    ));
    parent.cancel();
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("external cancellation must wake consumer")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
}

#[tokio::test]
async fn fake_http_sse_chain_retries_before_decoded_delta() {
    let transport = Arc::new(FakeTransport::new(vec![
        Response::Ready {
            status: 200,
            chunks: vec![],
        },
        Response::Ready {
            status: 200,
            chunks: vec![Ok(b"data: hello\n\ndata: [DONE]\n\n".to_vec())],
        },
    ]));
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        CancellationToken::new(),
        config(),
    ));

    assert!(matches!(
        stream.next().await,
        Some(Ok(ModelStreamEvent::TextDelta { text })) if text == "hello"
    ));
    assert_eq!(transport.calls(), 2);
}

#[tokio::test]
async fn fake_http_sse_chain_retries_invalid_utf8_before_decoded_delta() {
    let transport = Arc::new(FakeTransport::new(vec![
        Response::Ready {
            status: 200,
            chunks: vec![Ok(b"data: \xff\n\n".to_vec())],
        },
        Response::Ready {
            status: 200,
            chunks: vec![Ok(b"data: hello\n\n".to_vec())],
        },
    ]));
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        CancellationToken::new(),
        config(),
    ));

    assert!(matches!(
        stream.next().await,
        Some(Ok(ModelStreamEvent::TextDelta { text })) if text == "hello"
    ));
    assert_eq!(transport.calls(), 2);
}

#[tokio::test]
async fn fake_http_sse_chain_rejects_oversized_line_without_retry() {
    let transport = Arc::new(FakeTransport::new(vec![Response::Ready {
        status: 200,
        chunks: vec![Ok(vec![
            b'x';
            crate::transport::sse::MAX_SSE_LINE_BYTES + 1
        ])],
    }]));
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        CancellationToken::new(),
        config(),
    ));

    let error = stream
        .next()
        .await
        .expect("budget error event")
        .expect_err("oversized SSE line");
    assert_eq!(
        error.protocol_error().map(|protocol| protocol.kind()),
        Some(crate::ProtocolErrorKind::SseDecodeBudgetExceeded)
    );
    assert_eq!(transport.calls(), 1);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn fake_http_sse_chain_returns_midstream_failure_after_delta_without_retry() {
    let transport = Arc::new(FakeTransport::new(vec![Response::Ready {
        status: 200,
        chunks: vec![
            Ok(b"data: partial\n\n".to_vec()),
            Err(ModelError::transport(
                TransportErrorKind::Connection,
                Some("fake"),
            )),
        ],
    }]));
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        CancellationToken::new(),
        config(),
    ));

    assert!(matches!(
        stream.next().await,
        Some(Ok(ModelStreamEvent::TextDelta { text })) if text == "partial"
    ));
    assert!(
        matches!(stream.next().await, Some(Ok(ModelStreamEvent::Interrupted { error, .. })) if error.provider() == Some("fake"))
    );
    assert_eq!(transport.calls(), 1);
}

#[tokio::test]
async fn runtime_config_forwards_safe_retry_observations_to_registered_observer() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let runtime = {
        let observed = observed.clone();
        ModelRuntimeConfig::default()
            .with_retry(config())
            .with_retry_observer(Arc::new(move |observation: RetryObservation| {
                observed.lock().expect("observation lock").push(observation);
            }))
    };
    let transport = Arc::new(FakeTransport::new(vec![
        Response::Ready {
            status: 429,
            chunks: vec![],
        },
        Response::Ready {
            status: 200,
            chunks: vec![Ok(b"data: hello\n\n".to_vec())],
        },
    ]));
    let mut stream = Box::pin(super::runtime_http_sse_stream(
        &runtime,
        CancellationToken::new(),
        transport,
        Arc::new(request),
        Arc::<str>::from("fake"),
        decoders(),
    ));

    assert!(matches!(
        stream.next().await,
        Some(Ok(ModelStreamEvent::TextDelta { .. }))
    ));
    let observed = observed.lock().expect("observation lock");
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].attempt(), 1);
    assert_eq!(observed[0].max_attempts(), 2);
    assert_eq!(observed[0].delay(), Duration::ZERO);
    assert_eq!(observed[0].error_kind(), crate::RetryErrorKind::HttpStatus);
}

/// [回归测试] provider 已完成后，同 chunk 的坏帧不能把成功响应改成中断或重试。
#[tokio::test]
async fn test_sse_completed_response_ignores_malformed_tail() {
    let transport = Arc::new(FakeTransport::new(vec![Response::Ready {
        status: 200,
        chunks: vec![Ok(b"data: complete\n\ndata: \xff\n\n".to_vec())],
    }]));
    let decoders: SseDecoderFactory = Arc::new(|| {
        let decoder: SseDecoder = Arc::new(|event, _| {
            assert_eq!(event.data, "complete", "完成后的事件不得再交给 decoder");
            Ok(vec![ModelStreamEvent::Completed(
                crate::ModelResponse::try_new(
                    crate::ModelMessage::assistant_text("done"),
                    crate::StopReason::EndTurn,
                    None,
                    None,
                )?,
            )])
        });
        (decoder, completion_decoder())
    });
    let events = super::retrying_http_sse_stream(
        config(),
        CancellationToken::new(),
        None,
        transport.clone(),
        Arc::new(request),
        Arc::from("fake"),
        decoders,
    )
    .collect::<Vec<_>>()
    .await;
    assert!(
        matches!(events.as_slice(), [Ok(ModelStreamEvent::Completed(response))] if response.stop_reason() == &crate::StopReason::EndTurn)
    );
    assert_eq!(transport.calls(), 1);
}

#[tokio::test]
async fn external_cancellation_stops_fake_transport_connect() {
    let transport = Arc::new(FakeTransport::new(vec![Response::PendingConnect {
        started: None,
        cancelled: None,
    }]));
    let cancellation = CancellationToken::new();
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        cancellation.clone(),
        config(),
    ));

    tokio::task::yield_now().await;
    cancellation.cancel();
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("connect cancellation must resolve")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert_eq!(transport.calls(), 1);
}

#[tokio::test]
async fn external_cancellation_stops_fake_sse_body_read() {
    let transport = Arc::new(FakeTransport::new(vec![Response::PendingBody {
        started: None,
        cancelled: None,
    }]));
    let cancellation = CancellationToken::new();
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        cancellation.clone(),
        config(),
    ));

    tokio::task::yield_now().await;
    cancellation.cancel();
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("SSE read cancellation must resolve")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert_eq!(transport.calls(), 1);
}

/// [回归测试] 首字节已到但 SSE frame 未齐时，取消必须释放在途 body。
#[tokio::test]
async fn test_external_cancellation_stops_sse_after_first_bytes_before_delta() {
    let cancellation = CancellationToken::new();
    let waiting = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let transport = Arc::new(FakeTransport::new(vec![Response::ChunksThenPending {
        chunks: vec![b"data: incomplete".to_vec()],
        waiting: waiting.clone(),
        dropped: dropped.clone(),
    }]));
    let mut stream = Box::pin(stream_for(
        transport.clone(),
        cancellation.clone(),
        config(),
    ));
    time::timeout(Duration::from_secs(1), waiting.notified())
        .await
        .expect("首段字节已读入 parser，开始等待后续 body");
    cancellation.cancel();
    let error = time::timeout(Duration::from_secs(1), stream.next())
        .await
        .expect("取消必须唤醒消费方")
        .expect("应返回取消错误，不能产生未完整解码的 delta")
        .unwrap_err();
    assert!(error.is_cancelled(), "取消不得被误报为重试或中途断流");
    assert!(stream.next().await.is_none(), "取消后流应终止");
    time::timeout(Duration::from_secs(1), dropped.notified())
        .await
        .expect("取消必须释放仍在等待的 body");
    assert_eq!(transport.calls(), 1, "取消后不得发起重试");
}

#[tokio::test]
async fn external_cancellation_stops_fake_transport_backoff() {
    let transport = Arc::new(FakeTransport::new(vec![Response::Ready {
        status: 429,
        chunks: vec![],
    }]));
    let cancellation = CancellationToken::new();
    let retry = RetryConfig::default()
        .with_max_attempts(2)
        .with_base_delay(Duration::from_secs(60))
        .with_jitter(false);
    let mut stream = Box::pin(stream_for(transport.clone(), cancellation.clone(), retry));

    tokio::task::yield_now().await;
    cancellation.cancel();
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("backoff cancellation must resolve")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert_eq!(transport.calls(), 1);
}

#[tokio::test]
async fn abort_stops_fake_transport_connect_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let connect_started = Arc::new(Notify::new());
    let connect_cancelled = Arc::new(Notify::new());
    let transport = Arc::new(FakeTransport::new(vec![Response::PendingConnect {
        started: Some(connect_started.clone()),
        cancelled: Some(connect_cancelled.clone()),
    }]));
    let mut stream = Box::pin(stream_for(transport.clone(), parent.clone(), config()));

    time::timeout(Duration::from_millis(100), connect_started.notified())
        .await
        .expect("fake transport connect must begin before abort");
    stream.abort();
    time::timeout(Duration::from_millis(100), connect_cancelled.notified())
        .await
        .expect("abort must cancel fake transport connect");
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("abort must wake consumer")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert!(stream.next().await.is_none());
    assert_eq!(transport.calls(), 1);
    assert!(!parent.is_cancelled());
}

#[tokio::test]
async fn abort_stops_fake_sse_body_read_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let body_started = Arc::new(Notify::new());
    let body_cancelled = Arc::new(Notify::new());
    let transport = Arc::new(FakeTransport::new(vec![Response::PendingBody {
        started: Some(body_started.clone()),
        cancelled: Some(body_cancelled.clone()),
    }]));
    let mut stream = Box::pin(stream_for(transport.clone(), parent.clone(), config()));

    time::timeout(Duration::from_millis(100), body_started.notified())
        .await
        .expect("fake SSE body read must begin before abort");
    stream.abort();
    time::timeout(Duration::from_millis(100), body_cancelled.notified())
        .await
        .expect("abort must cancel fake SSE body read");
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("abort must wake consumer")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert!(stream.next().await.is_none());
    assert_eq!(transport.calls(), 1);
    assert!(!parent.is_cancelled());
}

/// [回归测试] 同步 decoder 已产出 delta 后，abort 仍须取消后续 body 读取。
#[tokio::test]
async fn test_abort_stops_sse_after_decoded_delta_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let waiting = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let transport = Arc::new(FakeTransport::new(vec![Response::ChunksThenPending {
        chunks: vec![b"data: partial\n\n".to_vec()],
        waiting: waiting.clone(),
        dropped: dropped.clone(),
    }]));
    let mut stream = Box::pin(stream_for(transport.clone(), parent.clone(), config()));
    assert!(matches!(
        time::timeout(Duration::from_secs(1), stream.next()).await.expect("应收到首个 delta"),
        Some(Ok(ModelStreamEvent::TextDelta { text })) if text == "partial"
    ));
    time::timeout(Duration::from_secs(1), waiting.notified())
        .await
        .expect("已解码首个 delta，开始等待后续 body");
    stream.abort();
    let error = time::timeout(Duration::from_secs(1), stream.next())
        .await
        .expect("abort 必须唤醒消费方")
        .expect("应返回取消错误")
        .unwrap_err();
    assert!(error.is_cancelled(), "abort 不得被误报为中途断流");
    assert!(stream.next().await.is_none(), "取消后流应终止");
    time::timeout(Duration::from_secs(1), dropped.notified())
        .await
        .expect("abort 必须释放仍在等待的 body");
    assert_eq!(transport.calls(), 1, "已发出 delta 后不得重试");
    assert!(!parent.is_cancelled(), "abort 不得反向取消父 token");
}

#[tokio::test]
async fn abort_stops_fake_transport_backoff_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let backoff_started = Arc::new(Notify::new());
    let observer = {
        let backoff_started = backoff_started.clone();
        Arc::new(move |_: RetryObservation| backoff_started.notify_one())
    };
    let transport = Arc::new(FakeTransport::new(vec![Response::Ready {
        status: 429,
        chunks: vec![],
    }]));
    let retry = RetryConfig::default()
        .with_max_attempts(2)
        .with_base_delay(Duration::from_secs(60))
        .with_jitter(false);
    let mut stream = Box::pin(super::retrying_http_sse_stream(
        retry,
        parent.clone(),
        Some(observer),
        transport.clone(),
        Arc::new(request),
        Arc::<str>::from("fake"),
        decoders(),
    ));

    time::timeout(Duration::from_millis(100), backoff_started.notified())
        .await
        .expect("fake transport must enter retry backoff before abort");
    stream.abort();
    let error = time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("abort must wake consumer")
        .expect("cancelled event")
        .unwrap_err();
    assert!(error.is_cancelled());
    assert!(stream.next().await.is_none());
    assert_eq!(transport.calls(), 1);
    assert!(!parent.is_cancelled());
}

#[tokio::test]
async fn drop_stops_fake_transport_connect_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let connect_started = Arc::new(Notify::new());
    let connect_cancelled = Arc::new(Notify::new());
    let transport = Arc::new(FakeTransport::new(vec![Response::PendingConnect {
        started: Some(connect_started.clone()),
        cancelled: Some(connect_cancelled.clone()),
    }]));
    let stream = stream_for(transport.clone(), parent.clone(), config());

    time::timeout(Duration::from_millis(100), connect_started.notified())
        .await
        .expect("fake transport connect must begin before drop");
    drop(stream);
    time::timeout(Duration::from_millis(100), connect_cancelled.notified())
        .await
        .expect("drop must release fake transport connect");
    assert_eq!(transport.calls(), 1);
    assert!(!parent.is_cancelled());
}

#[tokio::test]
async fn drop_stops_fake_sse_body_read_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let body_started = Arc::new(Notify::new());
    let body_cancelled = Arc::new(Notify::new());
    let transport = Arc::new(FakeTransport::new(vec![Response::PendingBody {
        started: Some(body_started.clone()),
        cancelled: Some(body_cancelled.clone()),
    }]));
    let stream = stream_for(transport.clone(), parent.clone(), config());

    time::timeout(Duration::from_millis(100), body_started.notified())
        .await
        .expect("fake SSE body read must begin before drop");
    drop(stream);
    time::timeout(Duration::from_millis(100), body_cancelled.notified())
        .await
        .expect("drop must release fake SSE body read");
    assert_eq!(transport.calls(), 1);
    assert!(!parent.is_cancelled());
}

#[tokio::test]
async fn drop_stops_fake_transport_backoff_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let backoff_started = Arc::new(Notify::new());
    let observer = {
        let backoff_started = backoff_started.clone();
        Arc::new(move |_: RetryObservation| backoff_started.notify_one())
    };
    let transport = Arc::new(FakeTransport::new(vec![Response::Ready {
        status: 429,
        chunks: vec![],
    }]));
    let retry = RetryConfig::default()
        .with_max_attempts(2)
        .with_base_delay(Duration::from_secs(60))
        .with_jitter(false);
    let stream = super::retrying_http_sse_stream(
        retry,
        parent.clone(),
        Some(observer),
        transport.clone(),
        Arc::new(request),
        Arc::<str>::from("fake"),
        decoders(),
    );

    time::timeout(Duration::from_millis(100), backoff_started.notified())
        .await
        .expect("fake transport must enter retry backoff before drop");
    drop(stream);
    tokio::task::yield_now().await;
    assert_eq!(transport.calls(), 1);
    assert!(!parent.is_cancelled());
}

#[tokio::test]
async fn subscription_http_quota_codes_are_terminal_without_retries() {
    for body in [
        br#"{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"plan allowance exhausted"}}"#.to_vec(),
        br#"{"error":{"code":"usage_limit_exceeded","message":"plan allowance exhausted"}}"#.to_vec(),
        br#"{"error":{"code":"rate_limit_exceeded","type":"insufficient_quota"}}"#.to_vec(),
        br#"{"code":"usage_limit_exceeded","message":"plan allowance exhausted"}"#.to_vec(),
    ] {
        let transport = Arc::new(FakeTransport::new(vec![Response::Ready { status: 429, chunks: vec![Ok(body.clone())] }]));
        let mut events = Box::pin(stream_for(transport.clone(), CancellationToken::new(), config()));
        let error = events.next().await.unwrap().unwrap_err();
        assert!(error.is_terminal_provider_failure());
        assert_eq!(error.diagnostic().body(), Some(std::str::from_utf8(&body).unwrap()));
        assert_eq!(transport.calls(), 1);
    }
}
