//! `InitGate`：单飞、等待者放弃、panic/失败/超时共享、成功缓存。

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;

use super::{spawn_init_task, InitGate};
use crate::actor::service::handoff::ManagedTasks;
use crate::domain::{ErrorCode, SwarmError};

type InitFuture = Pin<Box<dyn Future<Output = Result<u32, SwarmError>> + Send>>;

#[derive(Clone)]
struct Probe {
    calls: Arc<AtomicUsize>,
    release: Arc<Notify>,
    panic: bool,
}

impl Probe {
    fn new(panic: bool) -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            release: Arc::new(Notify::new()),
            panic,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn start(&self) -> impl FnOnce() -> InitFuture + Send + 'static {
        let calls = Arc::clone(&self.calls);
        let release = Arc::clone(&self.release);
        let panic = self.panic;
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                release.notified().await;
                if panic {
                    panic!("init exploded");
                }
                Ok(7u32)
            })
        }
    }

    async fn wait_started(&self) {
        while self.calls() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

fn run(
    gate: &Arc<InitGate<u32>>,
    tasks: &Arc<ManagedTasks>,
    probe: &Probe,
    budget: Duration,
    cache_success: bool,
) -> impl Future<Output = Result<u32, SwarmError>> + Send + 'static {
    let gate = Arc::clone(gate);
    let tasks = Arc::clone(tasks);
    let start = probe.start();
    async move {
        gate.run(budget, cache_success, start, move |future, publish| {
            spawn_init_task(&tasks, future, publish);
        })
        .await
    }
}

#[tokio::test]
async fn concurrent_waiters_share_one_initialization() {
    let tasks = ManagedTasks::new();
    let gate = InitGate::<u32>::new();
    let probe = Probe::new(false);
    let first = run(&gate, &tasks, &probe, Duration::from_secs(5), false);
    let second = run(&gate, &tasks, &probe, Duration::from_secs(5), false);
    let third = run(&gate, &tasks, &probe, Duration::from_secs(5), false);
    let releaser = {
        let probe = probe.clone();
        tokio::spawn(async move {
            probe.wait_started().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            probe.release.notify_one();
        })
    };
    let (a, b, c) = tokio::join!(first, second, third);
    releaser.await.expect("releaser join");
    assert_eq!(a.expect("first"), 7);
    assert_eq!(b.expect("second"), 7);
    assert_eq!(c.expect("third"), 7);
    assert_eq!(probe.calls(), 1, "one task served every waiter");
    assert_eq!(tasks.drain(Duration::from_secs(1)).await, 0);
}

/// The caller that started the init goes away; the shared task keeps running and
/// a later waiter still receives its result.
#[tokio::test]
async fn a_waiter_that_is_dropped_does_not_cancel_the_init() {
    let tasks = ManagedTasks::new();
    let gate = InitGate::<u32>::new();
    let probe = Probe::new(false);
    let leader = {
        let gate = Arc::clone(&gate);
        let tasks = Arc::clone(&tasks);
        let probe = probe.clone();
        tokio::spawn(
            async move { run(&gate, &tasks, &probe, Duration::from_secs(30), false).await },
        )
    };
    probe.wait_started().await;
    leader.abort();
    assert!(leader.await.expect_err("aborted").is_cancelled());

    let waiter = {
        let gate = Arc::clone(&gate);
        let tasks = Arc::clone(&tasks);
        let probe = probe.clone();
        tokio::spawn(async move { run(&gate, &tasks, &probe, Duration::from_secs(5), false).await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    probe.release.notify_one();
    assert_eq!(waiter.await.expect("join").expect("still running"), 7);
    assert_eq!(
        probe.calls(),
        1,
        "the cancellation did not restart the init"
    );
}

#[tokio::test]
async fn a_panicking_init_is_shared_and_the_gate_recovers() {
    let tasks = ManagedTasks::new();
    let gate = InitGate::<u32>::new();
    let probe = Probe::new(true);
    let first = run(&gate, &tasks, &probe, Duration::from_secs(5), false);
    let second = run(&gate, &tasks, &probe, Duration::from_secs(5), false);
    let releaser = {
        let probe = probe.clone();
        tokio::spawn(async move {
            probe.wait_started().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            probe.release.notify_one();
        })
    };
    let (a, b) = tokio::join!(first, second);
    releaser.await.expect("releaser join");
    let first_error = a.expect_err("panic is reported");
    let second_error = b.expect_err("the same panic is shared");
    assert_eq!(first_error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        first_error.details()["operation"],
        json!("local_init_task_lost")
    );
    assert_eq!(second_error.code(), first_error.code());
    assert_eq!(second_error.details(), first_error.details());
    assert_eq!(probe.calls(), 1);

    // The failed generation of the gate is reset: a later call starts one new
    // task and succeeds.
    let recovered = Probe::new(false);
    recovered.release.notify_one();
    let result = run(&gate, &tasks, &recovered, Duration::from_secs(5), false).await;
    assert_eq!(result.expect("the retry succeeds"), 7);
    assert_eq!(recovered.calls(), 1);
}

#[tokio::test]
async fn a_slow_init_times_out_every_waiter_and_still_finishes_once() {
    let tasks = ManagedTasks::new();
    let gate = InitGate::<u32>::new();
    let probe = Probe::new(false);
    let first = run(&gate, &tasks, &probe, Duration::from_millis(40), false);
    let second = run(&gate, &tasks, &probe, Duration::from_millis(40), false);
    let patient = run(&gate, &tasks, &probe, Duration::from_secs(5), false);
    let releaser = {
        let probe = probe.clone();
        tokio::spawn(async move {
            probe.wait_started().await;
            tokio::time::sleep(Duration::from_millis(120)).await;
            probe.release.notify_one();
        })
    };
    let (a, b, c) = tokio::join!(first, second, patient);
    releaser.await.expect("releaser join");
    for error in [a.expect_err("timeout"), b.expect_err("timeout")] {
        assert_eq!(error.code(), ErrorCode::QueueUnavailable);
        assert_eq!(
            error.details()["operation"],
            json!("local_attach_admission")
        );
        assert_eq!(error.details()["reason"], json!("local_admission_timeout"));
        assert_eq!(error.details()["retryable"], json!(true));
    }
    assert_eq!(c.expect("the shared init finished"), 7);
    assert_eq!(probe.calls(), 1, "a timeout never starts a second host");
}

#[tokio::test]
async fn a_failure_is_shared_but_not_cached() {
    let tasks = ManagedTasks::new();
    let gate = InitGate::<u32>::new();
    let attempts = Arc::new(AtomicUsize::new(0));
    let start = {
        let attempts = Arc::clone(&attempts);
        move || {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    Err(SwarmError::upstream_unavailable("first_attempt"))
                } else {
                    Ok(9u32)
                }
            }) as InitFuture
        }
    };
    let first = {
        let gate = Arc::clone(&gate);
        let tasks = Arc::clone(&tasks);
        async move {
            gate.run(
                Duration::from_secs(2),
                true,
                start,
                move |future, publish| {
                    spawn_init_task(&tasks, future, publish);
                },
            )
            .await
        }
    };
    let error = first.await.expect_err("the first attempt fails");
    assert_eq!(error.details()["operation"], json!("first_attempt"));
    let second = gate
        .run(
            Duration::from_secs(2),
            true,
            || Box::pin(async { Ok(9u32) }) as InitFuture,
            {
                let tasks = Arc::clone(&tasks);
                move |future, publish| spawn_init_task(&tasks, future, publish)
            },
        )
        .await
        .expect("a failure is not cached");
    assert_eq!(second, 9);
}

#[tokio::test]
async fn a_cached_success_is_returned_without_a_second_task() {
    let tasks = ManagedTasks::new();
    let gate = InitGate::<u32>::new();
    let probe = Probe::new(false);
    probe.release.notify_one();
    let first = run(&gate, &tasks, &probe, Duration::from_secs(2), true).await;
    assert_eq!(first.expect("first init"), 7);
    let second = gate
        .run(
            Duration::from_secs(2),
            true,
            || Box::pin(async { Ok(99u32) }) as InitFuture,
            {
                let tasks = Arc::clone(&tasks);
                move |future, publish| spawn_init_task(&tasks, future, publish)
            },
        )
        .await;
    assert_eq!(second.expect("cached"), 7);
    assert_eq!(probe.calls(), 1);
    assert!(gate.is_ready());
}

#[tokio::test(start_paused = true)]
async fn losing_the_publisher_after_every_waiter_left_does_not_poison_the_next_call() {
    let gate = InitGate::<u32>::new();
    let mut publisher = None;
    let mut first = Box::pin(gate.run(
        Duration::from_secs(1),
        true,
        || async { Ok(1) },
        |_, publish| publisher = Some(publish),
    ));
    assert!(futures::poll!(&mut first).is_pending());
    drop(first);
    drop(publisher.take().expect("the task held the publisher"));
    let next = gate
        .run(
            Duration::from_secs(1),
            true,
            || async { Ok(2) },
            |_, publish| publish(Ok(2)),
        )
        .await;
    assert_eq!(next.unwrap(), 2);
    assert!(gate.is_ready());
}
