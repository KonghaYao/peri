//! 单元测试用的假 launcher / worker；不进入生产构建。

#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::lifecycle::worker::{
    LaunchError, LaunchFailureCode, Worker, WorkerFuture, WorkerLauncher, WorkerSpec,
    WorkerStopError,
};

/// 假启动行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartBehaviour {
    /// 立即就绪。
    Ready,
    /// 以稳定分类失败。
    Fail(LaunchFailureCode),
}

/// 假停止行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopBehaviour {
    /// 确认退出。
    Clean,
    /// 无法证实退出。
    Unconfirmed,
}

#[derive(Debug)]
pub struct FakeLauncher {
    starts: Arc<AtomicUsize>,
    stops: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    start_delay: Duration,
    start_behaviour: Mutex<StartBehaviour>,
    stop_behaviour: Arc<Mutex<StopBehaviour>>,
}

impl Default for FakeLauncher {
    fn default() -> Self {
        Self {
            starts: Arc::new(AtomicUsize::new(0)),
            stops: Arc::new(AtomicUsize::new(0)),
            active: Arc::new(AtomicUsize::new(0)),
            start_delay: Duration::ZERO,
            start_behaviour: Mutex::new(StartBehaviour::Ready),
            stop_behaviour: Arc::new(Mutex::new(StopBehaviour::Clean)),
        }
    }
}

impl FakeLauncher {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_start_delay(mut self, delay: Duration) -> Self {
        self.start_delay = delay;
        self
    }

    pub fn set_start(&self, behaviour: StartBehaviour) {
        *self.start_behaviour.lock().unwrap() = behaviour;
    }

    pub fn set_stop(&self, behaviour: StopBehaviour) {
        *self.stop_behaviour.lock().unwrap() = behaviour;
    }

    #[must_use]
    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }

    /// 当前存活的假 worker 数。
    #[must_use]
    pub fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }
}

impl WorkerLauncher for FakeLauncher {
    fn start(&self, spec: WorkerSpec) -> WorkerFuture<'_, Result<Arc<dyn Worker>, LaunchError>> {
        let _ = spec;
        Box::pin(async move {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if !self.start_delay.is_zero() {
                tokio::time::sleep(self.start_delay).await;
            }
            match *self.start_behaviour.lock().unwrap() {
                StartBehaviour::Ready => {
                    self.active.fetch_add(1, Ordering::SeqCst);
                    let worker: Arc<dyn Worker> = Arc::new(FakeWorker {
                        stops: Arc::clone(&self.stops),
                        active: Arc::clone(&self.active),
                        stop_behaviour: Arc::clone(&self.stop_behaviour),
                    });
                    Ok(worker)
                }
                StartBehaviour::Fail(LaunchFailureCode::StartFailed) => {
                    Err(LaunchError::start_failed("fake start failure"))
                }
                StartBehaviour::Fail(LaunchFailureCode::BackendExited) => {
                    Err(LaunchError::backend_exited("fake backend exited"))
                }
                StartBehaviour::Fail(LaunchFailureCode::StopIncomplete) => Err(
                    LaunchError::stop_incomplete("fake runtime scope still owned"),
                ),
                StartBehaviour::Fail(LaunchFailureCode::Conflict) => {
                    Err(LaunchError::conflict("untrusted sandbox tmp: fake"))
                }
            }
        })
    }
}

#[derive(Debug)]
struct FakeWorker {
    stops: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    stop_behaviour: Arc<Mutex<StopBehaviour>>,
}

impl Worker for FakeWorker {
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>> {
        Box::pin(async move {
            self.stops.fetch_add(1, Ordering::SeqCst);
            match *self.stop_behaviour.lock().unwrap() {
                StopBehaviour::Clean => {
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                }
                StopBehaviour::Unconfirmed => {
                    Err(WorkerStopError::unconfirmed("fake stop was not confirmed"))
                }
            }
        })
    }
}
