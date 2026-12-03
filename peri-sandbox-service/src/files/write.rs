//! Anchored workspace writes, with per-file serialization and a deletion barrier.
//!
//! The owned write task retains its workspace lease, target lock, and upload
//! admission until the blocking job returns. A canceled HTTP request therefore
//! cannot allow a pending write to recreate a workspace after deletion.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::Manager;

use super::assert_managed_workspace;
use super::bridge::{FileBridge, TargetGuard, WriteAdmission};
use super::confined;
use super::path::{self, logical_path};

const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const SANDBOX_NOT_RUNNING: &str = "sandbox is not running.";
const COMMIT_TASK_FAILED: &str = "the confined workspace write task did not finish.";

/// 测试注入的观察点；生产路径使用 [`WriteHooks::default`]（全为 `None`）。
///
/// `before_commit` 在临时文件写好、第二次目录复核之前运行；`after_commit` 在
/// `rename` 提交之后、提交后复核之前运行。
#[derive(Default)]
pub(crate) struct WriteHooks {
    pub(crate) before_commit: Option<Box<dyn FnOnce() + Send>>,
    pub(crate) after_commit: Option<Box<dyn FnOnce() + Send>>,
}

/// 写入参数；测试可缩短 deadline 或注入观察点。
pub(crate) struct WriteOptions {
    pub(crate) timeout: Duration,
    pub(crate) hooks: WriteHooks,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            timeout: WRITE_TIMEOUT,
            hooks: WriteHooks::default(),
        }
    }
}

pub(crate) async fn write_workspace_bytes(
    manager: &Manager,
    bridge: &Arc<FileBridge>,
    logical_env_id: &str,
    path_value: &str,
    bytes: Vec<u8>,
    options: WriteOptions,
    admission: Option<WriteAdmission>,
) -> Result<u64, SwarmError> {
    let segments = path::validate_workspace_path(path_value, false)?;
    let size_bytes = bytes.len() as u64;
    let logical = logical_path(&segments);

    let manager = manager.clone();
    let bridge = Arc::clone(bridge);
    let logical_env_id = logical_env_id.to_owned();
    let WriteOptions { timeout, hooks } = options;
    let task = tokio::spawn(async move {
        // 写持有环境 lease；close 在触碰 instance、目录或绑定前等待它结算。
        let lease = manager.acquire_workspace_write(&logical_env_id).await;
        // 屏障内复检绑定：删除先赢时必须报 404，不能重建工作区目录。
        let description = manager
            .describe(&logical_env_id)
            .await
            .ok_or_else(|| SwarmError::new(ErrorCode::SandboxNotFound, SANDBOX_NOT_RUNNING))?;
        assert_managed_workspace(manager.root(), &description)?;

        let key = format!("{}\u{0}{}", description.sandbox_id, logical);
        let target = bridge.lock_target(&key).await?;

        let mut components = Vec::with_capacity(segments.len() + 2);
        components.push(description.sandbox_id);
        components.push("workspace".to_owned());
        components.extend(segments);
        let root = manager.root().to_path_buf();
        let deadline = Instant::now() + timeout;
        WriteJob {
            root,
            components,
            bytes,
            deadline,
            hooks,
            lease,
            target,
            admission,
        }
        .run()
        .await?;
        Ok::<u64, SwarmError>(size_bytes)
    });
    task.await
        .map_err(|_| SwarmError::new(ErrorCode::InternalError, COMMIT_TASK_FAILED))?
}

/// 一次阻塞原子写及其全部 guard。
///
/// guards 必须在阻塞任务闭包里存活到 I/O 返回；drop 由闭包结束触发。HTTP future
/// 被取消不会提前 drop 它们（任务本身是 detached 的）。
struct WriteJob {
    root: PathBuf,
    components: Vec<String>,
    bytes: Vec<u8>,
    deadline: Instant,
    hooks: WriteHooks,
    lease: crate::lifecycle::WorkspaceLease,
    target: TargetGuard,
    admission: Option<WriteAdmission>,
}

impl WriteJob {
    async fn run(self) -> Result<(), SwarmError> {
        let Self {
            root,
            components,
            bytes,
            deadline,
            hooks,
            lease,
            target,
            admission,
        } = self;
        let written = tokio::task::spawn_blocking(move || {
            // 只在 I/O 真正返回后释放；HTTP future 取消不会提前 drop。
            let _guards = (lease, target, admission);
            confined::write_confined(&root, &components, &bytes, deadline, hooks)
        })
        .await
        .map_err(|_| SwarmError::new(ErrorCode::InternalError, COMMIT_TASK_FAILED))?;
        // 只有阻塞任务真正返回（I/O 已放弃）才把错误交给调用方；调用方随后才释放
        // lease/目标锁/准入槽。
        written
    }
}

#[cfg(all(test, unix))]
#[path = "write_test.rs"]
mod tests;
