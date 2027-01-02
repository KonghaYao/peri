//! 真实 HTTP 背压、flush 屏障与关闭 owner 的排空/join 生命周期回归。

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{
    oneshot, Arc, BackpressurePolicy, Batcher, BatcherConfig, IngestionEvent, LangfuseClient,
    LangfuseError, ShutdownReport, WorkerOwner,
};
use crate::config::TelemetryConfig;
use crate::types::TraceBody;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// 正文按 magic 判压缩：生产默认 gzip，两种情况都解出 OTLP JSON。
fn request_body(bytes: &[u8]) -> serde_json::Value {
    let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut inflated = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_end(&mut inflated)
            .unwrap();
        inflated
    } else {
        bytes.to_vec()
    };
    serde_json::from_slice(&raw).unwrap()
}

fn event(id: &str) -> IngestionEvent {
    IngestionEvent::TraceCreate {
        id: id.into(),
        timestamp: "2026-01-01T00:00:00Z".into(),
        body: TraceBody {
            id: Some(id.into()),
            name: Some(id.into()),
            ..Default::default()
        },
        metadata: None,
    }
}

fn batcher(url: &str) -> Batcher {
    Batcher::new(
        LangfuseClient::new("test-public", "test-secret", url, 0),
        BatcherConfig {
            max_events: 1,
            flush_interval: Duration::from_secs(60),
            backpressure: BackpressurePolicy::DropNew,
            queue_capacity: 1,
            max_in_flight: 1,
            ..Default::default()
        },
        None,
    )
}

struct GatedIngestion {
    url: String,
    started: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
    worker: tokio::task::JoinHandle<Vec<serde_json::Value>>,
}

/// A real local HTTP gate, with no elapsed-time assumptions. The worker reads
/// the complete first OTLP request before announcing the barrier, then waits for
/// release. Connection: close makes each expected request use a separate socket.
async fn gated_ingestion(statuses: Vec<u16>) -> GatedIngestion {
    gated_ingestion_at(statuses, 0).await
}

async fn gated_ingestion_at(statuses: Vec<u16>, gate_index: usize) -> GatedIngestion {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (started_tx, started) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let worker = tokio::spawn(async move {
        let mut first_gate = Some((started_tx, release_rx));
        let mut bodies = Vec::new();
        {
            let indexed_statuses = statuses.into_iter().enumerate();
            for (index, status) in indexed_statuses {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut headers = HashMap::new();
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("POST /api/public/otel/v1/traces "));
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        headers.insert(key.to_ascii_lowercase(), value.trim().to_string());
                    }
                }
                let length = headers["content-length"].parse::<usize>().unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).await.unwrap();
                bodies.push(request_body(&body));
                if index == gate_index {
                    let (started, release) = first_gate.take().expect("one controlled HTTP gate");
                    started.send(()).unwrap();
                    release.await.unwrap();
                }
                let body = if status == 200 {
                    "{}"
                } else {
                    "private-response-marker"
                };
                let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
                reader
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
                reader.get_mut().shutdown().await.unwrap();
            }
        }
        bodies
    });
    GatedIngestion {
        url,
        started,
        release,
        worker,
    }
}

async fn park_pending_result<T>(
    mut pending: std::pin::Pin<&mut impl std::future::Future<Output = T>>,
) {
    std::future::poll_fn(|cx| {
        assert!(pending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
}

#[tokio::test]
async fn test_shutdown_owner_closes_admission_with_a_full_command_queue() {
    let server = gated_ingestion(vec![200, 200]).await;
    let batcher = batcher(&server.url);
    batcher.add(event("first")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();
    batcher.try_add(event("second")).unwrap();
    assert!(matches!(
        batcher.try_add(event("full")),
        Err(LangfuseError::QueueFull)
    ));

    let mut shutdown = Box::pin(batcher.shutdown());
    park_pending_result(shutdown.as_mut()).await;
    // This must change immediately even though HTTP is gated and the command
    // queue is full: closing cannot depend on enqueueing a Shutdown command.
    assert!(matches!(
        batcher.try_add(event("late")),
        Err(LangfuseError::ChannelClosed)
    ));
    server.release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap();
    assert!(batcher.worker_is_joined().await);
    let bodies = server.worker.await.unwrap();
    let ids = bodies
        .iter()
        .flat_map(|body| {
            body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|span| span["name"].as_str().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        ["first", "second"],
        "only accepted events drain, in their original order"
    );
}

#[tokio::test]
async fn test_shutdown_owner_cancelled_waiter_keeps_join_available_for_retry() {
    let server = gated_ingestion(vec![200]).await;
    let batcher = Arc::new(batcher(&server.url));
    batcher.add(event("accepted")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();
    let mut cancelled = Box::pin(batcher.shutdown());
    park_pending_result(cancelled.as_mut()).await;
    drop(cancelled);
    assert!(
        !batcher.worker_is_joined().await,
        "HTTP is still gated; cancellation cannot claim a join"
    );
    assert!(matches!(
        batcher.try_add(event("late")),
        Err(LangfuseError::ChannelClosed)
    ));

    let retry = tokio::spawn({
        let batcher = Arc::clone(&batcher);
        async move { batcher.shutdown().await }
    });
    server.release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), retry)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        batcher.worker_is_joined().await,
        "retry must actually join the original worker"
    );
    batcher.shutdown().await.unwrap();
    assert_eq!(
        server.worker.await.unwrap().len(),
        1,
        "retry must not submit the batch twice"
    );
}

#[tokio::test]
async fn test_shutdown_owner_concurrent_callers_keep_the_same_failed_but_joined_terminal() {
    let server = gated_ingestion(vec![500]).await;
    let batcher = batcher(&server.url);
    batcher.add(event("failed")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();
    let mut first = Box::pin(batcher.shutdown());
    let mut second = Box::pin(batcher.shutdown());
    park_pending_result(first.as_mut()).await;
    park_pending_result(second.as_mut()).await;
    server.release.send(()).unwrap();
    let (first, second) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(first, second)
    })
    .await
    .unwrap();
    let first = first.unwrap_err();
    let second = second.unwrap_err();
    assert!(matches!(first, LangfuseError::IngestionApi(_)));
    assert_eq!(first.to_string(), second.to_string());
    assert!(!first.to_string().contains("private-response-marker"));
    assert!(
        batcher.worker_is_joined().await,
        "HTTP delivery error is not an unjoined worker"
    );
    assert_eq!(
        batcher.shutdown().await.unwrap_err().to_string(),
        first.to_string()
    );
    assert_eq!(server.worker.await.unwrap().len(), 1);
}

#[tokio::test]
async fn test_shutdown_owner_does_not_wait_for_an_unpolled_blocked_producer() {
    let server = gated_ingestion(vec![200, 200]).await;
    let batcher = Batcher::new(
        LangfuseClient::new("test-public", "test-secret", &server.url, 0),
        BatcherConfig {
            max_events: 1,
            flush_interval: Duration::from_secs(60),
            backpressure: BackpressurePolicy::Block,
            queue_capacity: 1,
            max_in_flight: 1,
            ..Default::default()
        },
        None,
    );
    batcher.add(event("first")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();
    batcher.add(event("second")).await.unwrap();
    let mut blocked = Box::pin(batcher.add(event("unadmitted")));
    // The helper polls any Result-returning operation once. Do not poll this
    // producer again until shutdown finishes: its capacity waiter stays alive.
    park_pending_result(blocked.as_mut()).await;
    let mut shutdown = Box::pin(batcher.shutdown());
    park_pending_result(shutdown.as_mut()).await;
    server.release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("shutdown must not require an external producer to be polled")
        .unwrap();
    assert!(batcher.worker_is_joined().await);
    assert!(matches!(blocked.await, Err(LangfuseError::ChannelClosed)));
    assert_eq!(server.worker.await.unwrap().len(), 2);
}

#[tokio::test]
async fn test_shutdown_owner_reports_cancelled_worker_separately_from_http_failure() {
    let batcher = batcher("http://127.0.0.1:1");
    {
        let owner = batcher.worker.lock().await;
        match &*owner {
            WorkerOwner::Running(handle) => handle.abort(),
            WorkerOwner::Joined(_) => panic!("尚未调用 shutdown，不能已有 join 终态"),
        }
    }
    let error = batcher.shutdown().await.unwrap_err();
    assert!(matches!(
        error,
        LangfuseError::WorkerJoinFailed { cancelled: true }
    ));
    assert_eq!(
        error.to_string(),
        "Batch worker join failed (cancelled: true)"
    );
    assert!(batcher.worker_is_joined().await);
    assert_eq!(
        batcher.shutdown().await.unwrap_err().to_string(),
        error.to_string()
    );
    assert_eq!(
        batcher.flush().await.unwrap_err().to_string(),
        error.to_string()
    );
}

#[tokio::test]
async fn test_shutdown_owner_join_panic_keeps_safe_terminal_without_payload() {
    let mut owner = WorkerOwner::Running(tokio::spawn(async {
        panic!("private-worker-panic-marker");
    }));
    let error = owner.join().await.unwrap_err();
    assert!(matches!(
        error,
        LangfuseError::WorkerJoinFailed { cancelled: false }
    ));
    assert_eq!(
        error.to_string(),
        "Batch worker join failed (cancelled: false)"
    );
    assert!(!error.to_string().contains("private-worker-panic-marker"));
    assert!(matches!(owner, WorkerOwner::Joined(_)));
    assert_eq!(
        owner.join().await.unwrap_err().to_string(),
        error.to_string()
    );
}

/// Turn confirmation must not erase lifetime delivery evidence, and observing
/// that failure repeatedly must not inflate the final batch count.
#[tokio::test]
async fn test_shutdown_owner_counts_observed_and_unobserved_http_failures_once() {
    let server = gated_ingestion(vec![400, 400]).await;
    let batcher = batcher(&server.url);
    batcher.add(event("observed-turn-failure")).await.unwrap();
    server.started.await.unwrap();
    server.release.send(()).unwrap();
    let turn_result = batcher.flush().await;
    let clean_turn_result = batcher.flush().await;

    batcher
        .add(event("unobserved-final-failure"))
        .await
        .unwrap();
    let shutdown_result = batcher.shutdown().await;
    let repeated_result = batcher.shutdown().await;
    let closed_flush_result = batcher.flush().await;
    let requests = server.worker.await.unwrap();

    assert_eq!(requests.len(), 2);
    assert!(matches!(turn_result, Err(LangfuseError::IngestionApi(_))));
    assert!(
        clean_turn_result.is_ok(),
        "turn confirmation remains incremental"
    );
    let expected = "2 batch submission(s) failed before the flush barrier";
    // shutdown 与关闭后的 flush 各自返回不同结果类型，统一到错误摘要上比较。
    let observed = [
        shutdown_result.map(|_| ()),
        repeated_result.map(|_| ()),
        closed_flush_result.map(|_| ()),
    ];
    for result in observed {
        match result {
            Err(LangfuseError::IngestionApi(summary)) => {
                assert_eq!(summary, expected);
                assert!(!summary.contains("private-response-marker"));
            }
            other => panic!("expected cumulative delivery failure, got {other:?}"),
        }
    }
}

/// [回归测试] HTTP 发送阻塞期间，DropOldest 必须替换命令队列中的最旧事件。
/// 先完整收齐在途请求再填满队列，避免靠调度或 sleep 猜测背压窗口。
async fn assert_drop_oldest_admission_keeps_newest(use_try_add: bool) {
    let server = gated_ingestion(vec![200, 200]).await;
    let batcher = Batcher::new(
        LangfuseClient::new("test-public", "test-secret", &server.url, 0),
        BatcherConfig {
            max_events: 2,
            flush_interval: Duration::from_secs(60),
            backpressure: BackpressurePolicy::DropOldest,
            queue_capacity: 2,
            max_in_flight: 1,
            ..Default::default()
        },
        None,
    );
    batcher.add(event("inflight0")).await.unwrap();
    batcher.add(event("inflight1")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .expect("首批 HTTP 必须到达门控")
        .unwrap();
    batcher.try_add(event("oldest")).unwrap();
    batcher.try_add(event("kept")).unwrap();
    let admission = if use_try_add {
        batcher.try_add(event("newest"))
    } else {
        batcher.add(event("newest")).await
    };
    let dropped = batcher.dropped_count();
    // 即使旧实现返回 QueueFull，也先收敛真实任务，再断言事件身份。
    server.release.send(()).unwrap();
    let bodies = tokio::time::timeout(Duration::from_secs(5), async {
        batcher.shutdown().await.unwrap();
        server.worker.await.unwrap()
    })
    .await
    .expect("已准入事件必须排空且 HTTP task 必须退出");
    let ids = bodies
        .iter()
        .flat_map(|body| {
            body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|span| span["name"].as_str().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        ["inflight0", "inflight1", "kept", "newest"],
        "在途批次不变，队列应丢 oldest 并保留 newest；准入结果: {admission:?}"
    );
    assert!(admission.is_ok(), "替换最旧事件后新事件必须准入");
    assert_eq!(dropped, 1, "替换的旧事件必须计入丢弃统计");
    assert!(batcher.worker_is_joined().await);
}

#[tokio::test]
async fn test_backpressure_drop_oldest_add_preserves_newest_http_identity() {
    assert_drop_oldest_admission_keeps_newest(false).await;
}

#[tokio::test]
async fn test_backpressure_drop_oldest_try_add_preserves_newest_http_identity() {
    assert_drop_oldest_admission_keeps_newest(true).await;
}

fn http_span_ids(bodies: &[serde_json::Value]) -> Vec<&str> {
    bodies
        .iter()
        .flat_map(|body| {
            body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|span| span["name"].as_str().unwrap())
        })
        .collect()
}

#[tokio::test]
async fn test_backpressure_flush_prefix_is_protected_even_after_waiter_cancellation() {
    for cancel_flush in [false, true] {
        let server = gated_ingestion(vec![200, 200]).await;
        let batcher = Batcher::try_new(
            LangfuseClient::new("pk-test", "sk-test", &server.url, 0),
            BatcherConfig {
                max_events: 2,
                flush_interval: Duration::from_secs(60),
                backpressure: BackpressurePolicy::DropOldest,
                queue_capacity: 2,
                max_in_flight: 1,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        batcher.try_add(event("inflight0")).unwrap();
        batcher.try_add(event("inflight1")).unwrap();
        tokio::time::timeout(Duration::from_secs(5), server.started)
            .await
            .unwrap()
            .unwrap();
        batcher.try_add(event("protected")).unwrap();
        let mut flush = Some(Box::pin(batcher.flush()));
        park_pending_result(flush.as_mut().unwrap().as_mut()).await;
        // flush 已入队，保护它之前的 protected；取消调用方不得撤销该屏障。
        if cancel_flush {
            drop(flush.take());
        }
        let replacement = batcher.try_add(event("rejected"));
        server.release.send(()).unwrap();
        let bodies = tokio::time::timeout(Duration::from_secs(5), async {
            if let Some(flush) = flush {
                flush.await.unwrap();
            }
            batcher.shutdown().await.unwrap();
            server.worker.await.unwrap()
        })
        .await
        .expect("flush 与关闭必须完成");
        assert!(matches!(replacement, Err(LangfuseError::QueueFull)));
        assert_eq!(
            http_span_ids(&bodies),
            ["inflight0", "inflight1", "protected"]
        );
        assert!(batcher.worker_is_joined().await);
    }
}

#[tokio::test]
async fn test_backpressure_replacement_stays_after_flush_barrier() {
    let server = gated_ingestion(vec![200, 200]).await;
    let batcher = Batcher::new(
        LangfuseClient::new("pk-test", "sk-test", &server.url, 0),
        BatcherConfig {
            max_events: 3,
            flush_interval: Duration::from_secs(60),
            backpressure: BackpressurePolicy::DropOldest,
            queue_capacity: 3,
            max_in_flight: 1,
            ..Default::default()
        },
        None,
    );
    for id in ["inflight0", "inflight1", "inflight2"] {
        batcher.try_add(event(id)).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();
    let (ack, response) = oneshot::channel();
    batcher.admission.flush_command(ack).await.unwrap();
    batcher.try_add(event("oldest")).unwrap();
    batcher.try_add(event("kept")).unwrap();
    let replacement = batcher.try_add(event("newest"));
    server.release.send(()).unwrap();
    let (ack, bodies) = tokio::time::timeout(Duration::from_secs(5), async {
        let ack = response.await.expect("Flush ack 不得被驱逐");
        batcher.shutdown().await.unwrap();
        (ack, server.worker.await.unwrap())
    })
    .await
    .unwrap();
    assert!(replacement.is_ok());
    batcher.failures.observe(ack.failures).unwrap();
    assert_eq!(
        http_span_ids(&bodies),
        ["inflight0", "inflight1", "inflight2", "kept", "newest"]
    );
}

#[tokio::test]
async fn test_flush_barrier_does_not_wait_for_later_http_batch() {
    // 第二个 HTTP 批次暂停；第一批后的公共 flush 必须可以先返回。
    let server = gated_ingestion_at(vec![200, 200], 1).await;
    let batcher = Batcher::new(
        LangfuseClient::new("pk-test", "sk-test", &server.url, 0),
        BatcherConfig {
            max_events: 2,
            flush_interval: Duration::from_secs(60),
            backpressure: BackpressurePolicy::Block,
            queue_capacity: 2,
            max_in_flight: 1,
            ..Default::default()
        },
        None,
    );
    batcher.try_add(event("before")).unwrap();
    let mut flush = Box::pin(batcher.flush());
    park_pending_result(flush.as_mut()).await;
    batcher.add(event("after0")).await.unwrap();
    batcher.add(event("after1")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();
    let flush_result = tokio::time::timeout(Duration::from_secs(1), flush).await;
    server.release.send(()).unwrap();
    let bodies = tokio::time::timeout(Duration::from_secs(5), async {
        batcher.shutdown().await.unwrap();
        server.worker.await.unwrap()
    })
    .await
    .unwrap();
    flush_result
        .expect("屏障不能等待它之后的 HTTP 请求")
        .unwrap();
    assert_eq!(http_span_ids(&bodies), ["before", "after0", "after1"]);
}

/// [契约 §5.2 / D6] 关闭期限到期不能谎报 Complete，也不能取走或 abort owner：真实阻塞 IO
/// 跨**两次宿主 shutdown** 收敛到同一终态。第一次只报告 Pending（worker 未 join、事件仍在
/// 途），放行 IO 后第二次调用必须重入同一个 join 并完成全部交付。
#[tokio::test]
async fn test_shutdown_grace_retains_the_owner_across_two_host_shutdowns() {
    let server = gated_ingestion(vec![200]).await;
    let batcher = Batcher::try_new(
        LangfuseClient::new("pk-test", "sk-test", &server.url, 0),
        BatcherConfig {
            max_events: 1,
            flush_interval: Duration::from_secs(60),
            backpressure: BackpressurePolicy::DropNew,
            queue_capacity: 1,
            max_in_flight: 1,
            telemetry: TelemetryConfig {
                shutdown_grace: Duration::from_millis(50),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    )
    .unwrap();
    batcher.try_add(event("blocked-io")).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.started)
        .await
        .unwrap()
        .unwrap();

    // 首次宿主关闭：HTTP 仍被门控，期限到期只报告 Pending。
    let first = batcher
        .shutdown()
        .await
        .expect_err("阻塞 IO 未返回时不得报告完成");
    match first {
        LangfuseError::Pending { counts } => {
            assert_eq!(counts.pending_events, 1, "在途事件仍是待交付：{counts:?}");
            assert_eq!(counts.failed_events, 0, "期限到期不是事件失败：{counts:?}");
            assert!(
                counts.active_tasks >= 1,
                "未 join 的 worker 本身就是活跃任务，不能被当成无活跃任务：{counts:?}"
            );
        }
        other => panic!("期限到期必须报告 Pending，实际 {other:?}"),
    }
    assert!(
        !batcher.worker_is_joined().await,
        "期限到期不得取走 join 句柄或 abort worker"
    );

    // 第二次宿主关闭（同一 owner）：放行真实阻塞 IO 后必须收敛到同一终态。
    server.release.send(()).unwrap();
    assert!(
        matches!(batcher.shutdown().await, Ok(ShutdownReport::Complete)),
        "重入关闭必须在真实 IO 返回后完成交付"
    );
    assert!(batcher.worker_is_joined().await);
    assert_eq!(
        server.worker.await.unwrap().len(),
        1,
        "重入关闭不得重发已接受的事件"
    );
}

#[tokio::test]
async fn test_batcher_legacy_retry_field_never_overrides_client_http_policy() {
    // 迁移说明：契约 §3.1 已删除 `BatcherConfig` 的旧 `max_retries` 字段（不加 shim），
    // 本用例保留原用意——HTTP 重试策略只由 client 拥有——改为直接断言请求次数与结果
    // 完全由 client 的重试上限决定，Batcher 配置面不再提供任何重试开关。
    for (client_retries, statuses) in [(1, vec![503, 200]), (0, vec![503])] {
        let expected_requests = statuses.len();
        let server = gated_ingestion(statuses).await;
        let batcher = Batcher::try_new(
            LangfuseClient::new("pk-test", "sk-test", &server.url, client_retries),
            BatcherConfig {
                max_events: 1,
                flush_interval: Duration::from_secs(60),
                backpressure: BackpressurePolicy::DropNew,
                queue_capacity: 1,
                max_in_flight: 1,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        batcher.try_add(event("retryevent")).unwrap();
        tokio::time::timeout(Duration::from_secs(5), server.started)
            .await
            .unwrap()
            .unwrap();
        server.release.send(()).unwrap();
        let (result, bodies) = tokio::time::timeout(Duration::from_secs(5), async {
            let result = batcher.shutdown().await;
            (result, server.worker.await.unwrap())
        })
        .await
        .expect("实际 retry 与 worker join 必须收敛");
        assert_eq!(bodies.len(), expected_requests);
        assert_eq!(result.is_ok(), client_retries == 1);
        assert!(batcher.worker_is_joined().await);
        if let Err(error) = result {
            assert!(!error.to_string().contains("private-response-marker"));
        }
    }
}

#[derive(Clone, Default)]
struct WarnCounter(Arc<AtomicUsize>);

impl WarnCounter {
    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

impl tracing::Subscriber for WarnCounter {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// 清理延期：跨 owner 的 Busy 竞争只降级为调试日志，真实删除失败仍保留 WARN。
#[test]
fn spool_cleanup_busy_deferral_is_not_a_warning() {
    use crate::spool::SpoolError;

    let warnings = WarnCounter::default();
    tracing::subscriber::with_default(warnings.clone(), || {
        super::shutdown::log_cleanup_deferred(&SpoolError::Busy);
        assert_eq!(warnings.count(), 0, "Busy 竞争不得产生 WARN");
        super::shutdown::log_cleanup_deferred(&SpoolError::Unavailable);
        assert_eq!(warnings.count(), 1, "真实删除失败必须保留 WARN");
    });
}
