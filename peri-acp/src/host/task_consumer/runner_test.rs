//! 共享 runner 生命周期：基线→就绪→驱动顺序、重连 Keep/Cancel、drain 与超时 abort。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{run, Backend, Reconnect, ReconnectPolicy};
use crate::host::task_consumer::jobs::Scheduler;
use crate::host::task_consumer::retry::RetryPolicy;

fn quick_policy(action: Reconnect) -> ReconnectPolicy {
    ReconnectPolicy {
        backoff: RetryPolicy::exponential(Duration::from_millis(1), 2, Duration::from_millis(1)),
        action,
    }
}

struct LifecycleBackend {
    cancel: CancellationToken,
    events: Arc<Mutex<Vec<String>>>,
    policy: ReconnectPolicy,
    fail_connects: usize,
    fail_refreshes: usize,
    drives: usize,
    sessions_before_cancel: usize,
}

impl LifecycleBackend {
    fn new(
        cancel: CancellationToken,
        events: Arc<Mutex<Vec<String>>>,
        policy: ReconnectPolicy,
    ) -> Self {
        Self {
            cancel,
            events,
            policy,
            fail_connects: 0,
            fail_refreshes: 0,
            drives: 0,
            sessions_before_cancel: 1,
        }
    }

    fn record(&self, event: impl Into<String>) {
        self.events.lock().expect("events lock").push(event.into());
    }
}

#[async_trait]
impl Backend for LifecycleBackend {
    type Session = ();

    fn name(&self) -> &'static str {
        "lifecycle-fake"
    }

    async fn connect(&mut self) -> Result<(), String> {
        if self.fail_connects > 0 {
            self.fail_connects -= 1;
            self.record("connect:err");
            return Err("subscription unavailable".into());
        }
        self.record("connect");
        Ok(())
    }

    async fn refresh(&mut self, _session: &mut ()) -> Result<(), String> {
        if self.fail_refreshes > 0 {
            self.fail_refreshes -= 1;
            self.record("refresh:err");
            return Err("baseline failed".into());
        }
        self.record("refresh:ok");
        Ok(())
    }

    async fn drive(&mut self, _session: ()) {
        self.record("drive");
        self.drives += 1;
        if self.drives >= self.sessions_before_cancel {
            self.cancel.cancel();
        }
    }

    async fn set_ready(&mut self, ready: bool) -> Result<(), String> {
        self.record(format!("ready:{ready}"));
        Ok(())
    }

    async fn on_shutdown(&mut self, timeout: Duration) -> usize {
        self.record(format!("shutdown:{}", timeout.as_millis()));
        0
    }

    fn reconnect_policy(&self) -> ReconnectPolicy {
        self.policy
    }
}

async fn run_lifecycle(backend: &mut LifecycleBackend, cancel: &CancellationToken) {
    run_lifecycle_events(backend, cancel).await;
}

async fn run_lifecycle_events<B: Backend + Send>(backend: &mut B, cancel: &CancellationToken) {
    tokio::time::timeout(Duration::from_secs(1), run(backend, cancel))
        .await
        .expect("runner must finish promptly");
}

fn recorded_events(events: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    events.lock().expect("events lock").clone()
}

#[tokio::test]
async fn run_orders_connect_baseline_before_ready_and_withdraws_after_drive() {
    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = LifecycleBackend::new(
        cancel.clone(),
        events.clone(),
        quick_policy(Reconnect::Keep),
    );

    run_lifecycle(&mut backend, &cancel).await;

    assert_eq!(
        recorded_events(&events),
        [
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
        ]
    );
}

#[tokio::test]
async fn run_without_readiness_protocol_orders_baseline_before_drive() {
    struct NoReadyBackend {
        cancel: CancellationToken,
        events: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Backend for NoReadyBackend {
        type Session = ();

        fn name(&self) -> &'static str {
            "no-ready-fake"
        }

        async fn connect(&mut self) -> Result<(), String> {
            self.events.lock().unwrap().push("connect".into());
            Ok(())
        }

        async fn refresh(&mut self, _session: &mut ()) -> Result<(), String> {
            self.events.lock().unwrap().push("refresh:ok".into());
            Ok(())
        }

        async fn drive(&mut self, _session: ()) {
            self.events.lock().unwrap().push("drive".into());
            self.cancel.cancel();
        }

        async fn on_shutdown(&mut self, timeout: Duration) -> usize {
            self.events
                .lock()
                .unwrap()
                .push(format!("shutdown:{}", timeout.as_millis()));
            0
        }

        fn reconnect_policy(&self) -> ReconnectPolicy {
            ReconnectPolicy::keep()
        }
    }

    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = NoReadyBackend {
        cancel: cancel.clone(),
        events: events.clone(),
    };

    run_lifecycle_events(&mut backend, &cancel).await;

    assert_eq!(
        recorded_events(&events),
        ["connect", "refresh:ok", "drive", "shutdown:5000"]
    );
}

#[tokio::test(start_paused = true)]
async fn run_consecutive_baseline_failures_grow_backoff_until_ready() {
    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend =
        LifecycleBackend::new(cancel.clone(), events.clone(), ReconnectPolicy::keep());
    backend.fail_refreshes = 3;

    let start = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), run(&mut backend, &cancel))
        .await
        .expect("runner must finish promptly");

    // 3 次连续基线失败：200 + 400 + 800ms；成功后基线+就绪才重置。
    assert_eq!(start.elapsed(), Duration::from_millis(1_400));
    assert_eq!(
        recorded_events(&events),
        [
            "connect",
            "refresh:err",
            "ready:false",
            "connect",
            "refresh:err",
            "ready:false",
            "connect",
            "refresh:err",
            "ready:false",
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
        ]
    );
}

#[tokio::test]
async fn run_baseline_failure_stays_not_ready_and_reconnects() {
    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = LifecycleBackend::new(
        cancel.clone(),
        events.clone(),
        quick_policy(Reconnect::Keep),
    );
    backend.fail_refreshes = 1;
    backend.sessions_before_cancel = 1;

    run_lifecycle(&mut backend, &cancel).await;

    assert_eq!(
        recorded_events(&events),
        [
            "connect",
            "refresh:err",
            "ready:false",
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
        ]
    );
}

#[tokio::test]
async fn run_connect_failure_withdraws_ready_and_recovers() {
    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = LifecycleBackend::new(
        cancel.clone(),
        events.clone(),
        quick_policy(Reconnect::Keep),
    );
    backend.fail_connects = 1;

    run_lifecycle(&mut backend, &cancel).await;

    assert_eq!(
        recorded_events(&events),
        [
            "connect:err",
            "ready:false",
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
        ]
    );
}

#[tokio::test]
async fn run_reconnect_keep_preserves_session_work_across_subscriptions() {
    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = LifecycleBackend::new(
        cancel.clone(),
        events.clone(),
        quick_policy(Reconnect::Keep),
    );
    backend.sessions_before_cancel = 2;

    run_lifecycle(&mut backend, &cancel).await;

    assert_eq!(
        recorded_events(&events),
        [
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "ready:false",
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
        ]
    );
}

#[tokio::test]
async fn run_reconnect_cancel_shuts_down_session_before_withdrawing_ready() {
    let cancel = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = LifecycleBackend::new(
        cancel.clone(),
        events.clone(),
        quick_policy(Reconnect::Cancel),
    );
    backend.sessions_before_cancel = 2;

    run_lifecycle(&mut backend, &cancel).await;

    assert_eq!(
        recorded_events(&events),
        [
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
            "connect",
            "refresh:ok",
            "ready:true",
            "drive",
            "shutdown:5000",
            "ready:false",
        ]
    );
}

struct DrainBackend {
    cancel: CancellationToken,
    root: CancellationToken,
    scheduler: Scheduler<&'static str, ()>,
    remaining: Arc<AtomicUsize>,
    timeout_ms: Arc<AtomicUsize>,
}

#[async_trait]
impl Backend for DrainBackend {
    type Session = ();

    fn name(&self) -> &'static str {
        "drain-fake"
    }

    async fn connect(&mut self) -> Result<(), String> {
        Ok(())
    }

    async fn refresh(&mut self, _session: &mut ()) -> Result<(), String> {
        Ok(())
    }

    async fn drive(&mut self, _session: ()) {
        self.cancel.cancel();
    }

    async fn set_ready(&mut self, _ready: bool) -> Result<(), String> {
        Ok(())
    }

    async fn on_shutdown(&mut self, timeout: Duration) -> usize {
        self.timeout_ms
            .store(timeout.as_millis() as usize, Ordering::SeqCst);
        self.root.cancel();
        let outcome = self.scheduler.drain(timeout, |_| {}).await;
        let remaining = if outcome.drained {
            0
        } else {
            outcome.remaining
        };
        self.remaining.store(remaining, Ordering::SeqCst);
        remaining
    }

    fn reconnect_policy(&self) -> ReconnectPolicy {
        ReconnectPolicy::keep()
    }
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn run_shutdown_drains_cancelled_jobs_within_timeout() {
    let cancel = CancellationToken::new();
    let root = CancellationToken::new();
    let mut scheduler: Scheduler<&'static str, ()> = Scheduler::new(root.clone(), None);
    let observed = Arc::new(AtomicUsize::new(0));
    let job_observed = Arc::clone(&observed);
    assert!(scheduler.spawn("job", (), move |task_cancel| async move {
        task_cancel.cancelled().await;
        job_observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    let remaining = Arc::new(AtomicUsize::new(usize::MAX));
    let timeout_ms = Arc::new(AtomicUsize::new(0));
    let mut backend = DrainBackend {
        cancel: cancel.clone(),
        root,
        scheduler,
        remaining: remaining.clone(),
        timeout_ms: timeout_ms.clone(),
    };

    run_lifecycle_drain(&mut backend, &cancel).await;

    assert_eq!(observed.load(Ordering::SeqCst), 1);
    assert_eq!(remaining.load(Ordering::SeqCst), 0);
    assert_eq!(timeout_ms.load(Ordering::SeqCst), 5_000);
    assert!(!backend.scheduler.has_jobs());
}

#[tokio::test(start_paused = true)]
async fn run_aborts_jobs_after_drain_timeout() {
    let cancel = CancellationToken::new();
    let root = CancellationToken::new();
    let mut scheduler: Scheduler<&'static str, ()> = Scheduler::new(root.clone(), None);
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&dropped);
    assert!(scheduler.spawn("hang", (), move |_| async move {
        let _flag = DropFlag(flag);
        std::future::pending::<Result<(), String>>().await
    }));
    let remaining = Arc::new(AtomicUsize::new(usize::MAX));
    let timeout_ms = Arc::new(AtomicUsize::new(0));
    let mut backend = DrainBackend {
        cancel: cancel.clone(),
        root,
        scheduler,
        remaining: remaining.clone(),
        timeout_ms: timeout_ms.clone(),
    };

    let start = tokio::time::Instant::now();
    run(&mut backend, &cancel).await;

    assert_eq!(remaining.load(Ordering::SeqCst), 1);
    assert_eq!(timeout_ms.load(Ordering::SeqCst), 5_000);
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!backend.scheduler.has_jobs());
}

async fn run_lifecycle_drain(backend: &mut DrainBackend, cancel: &CancellationToken) {
    tokio::time::timeout(Duration::from_secs(1), run(backend, cancel))
        .await
        .expect("runner must finish promptly");
}
