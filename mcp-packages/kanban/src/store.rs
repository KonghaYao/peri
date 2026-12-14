//! 工作区看板存储：`<workspace>/.peri/kanban/<goal-id>.md`。
//!
//! 读取不自动修复；目录不存在视为空看板。写入使用同目录临时文件 + rename，
//! 写失败清理临时文件并保留原文件。写 action 在读取前同时取得进程内互斥锁
//! 与工作区文件锁，直至原子替换完成。

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, MutexGuard};

use crate::parser::{parse_goal_at, render_goal};
use crate::types::{validate_goal_id, Goal, KanbanError};

const KANBAN_DIR: [&str; 2] = [".peri", "kanban"];
const WRITE_LOCK_WAIT: Duration = Duration::from_secs(2);
const WRITE_LOCK_POLL: Duration = Duration::from_millis(10);

/// 锁文件独立于会被 rename 替换的 goal 文件。只关闭句柄，不删除仍可能有等待者的文件。
#[derive(Debug)]
pub(crate) struct BoardWriteGuard<'a> {
    _file: File,
    _operation: MutexGuard<'a, ()>,
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 进程级共享锁表：每 turn 新建的 tool/store 必须命中同一把锁，否则两个会话
/// 会基于同一份旧文件互相覆盖。
type OperationLocks = HashMap<PathBuf, Weak<Mutex<()>>>;
static OPERATION_LOCKS: OnceLock<Mutex<OperationLocks>> = OnceLock::new();

fn operation_lock_key(workspace_root: &Path) -> PathBuf {
    fs::canonicalize(workspace_root).unwrap_or_else(|_| {
        if workspace_root.is_absolute() {
            workspace_root.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(workspace_root))
                .unwrap_or_else(|_| workspace_root.to_path_buf())
        }
    })
}

fn shared_operation_lock(workspace_root: &Path) -> Arc<Mutex<()>> {
    let key = operation_lock_key(workspace_root);
    let registry = OPERATION_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = registry.lock();
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    // 仅在新增时清理；最后一个 store/tool 或外部锁句柄释放后无需常驻。
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

/// 一个工作区一个 store；工具只通过本类型读写看板文件。
pub struct KanbanStore {
    workspace_root: PathBuf,
    write_lock: Mutex<()>,
    operation_lock: Arc<Mutex<()>>,
}

impl fmt::Debug for KanbanStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KanbanStore")
            .field("workspace_root", &self.workspace_root)
            .finish_non_exhaustive()
    }
}

impl KanbanStore {
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let workspace_root = workspace_root.into();
        let operation_lock = shared_operation_lock(&workspace_root);
        Self {
            workspace_root,
            write_lock: Mutex::new(()),
            operation_lock,
        }
    }

    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// 同一 workspace root 的进程级 operation lock；工具在所有 action 的
    /// load→save 区间持有它。
    #[must_use]
    pub fn operation_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.operation_lock)
    }

    #[must_use]
    pub fn kanban_dir(&self) -> PathBuf {
        let mut directory = self.workspace_root.clone();
        for part in KANBAN_DIR {
            directory.push(part);
        }
        directory
    }

    /// 仅在工具的 spawn_blocking 内调用。两层锁共用一个等待预算。
    pub(crate) fn begin_write(
        &self,
        cancelled: &AtomicBool,
    ) -> Result<BoardWriteGuard<'_>, KanbanError> {
        self.begin_write_with_wait(cancelled, WRITE_LOCK_WAIT)
    }

    pub(super) fn begin_write_with_wait(
        &self,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<BoardWriteGuard<'_>, KanbanError> {
        let deadline = Instant::now() + wait;
        let directory = self.kanban_dir();
        let path = directory.join(".write.lock");
        if cancelled.load(Ordering::SeqCst) {
            return Err(KanbanError::cancelled(&path));
        }
        fs::create_dir_all(&directory)
            .map_err(|error| KanbanError::io(&directory, "create kanban directory", &error))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| KanbanError::io(&path, "open kanban write lock", &error))?;
        loop {
            if cancelled.load(Ordering::SeqCst) {
                return Err(KanbanError::cancelled(&path));
            }
            // 其他进程占锁时放开本进程的读操作。
            if let Some(operation) = self.operation_lock.try_lock() {
                match file.try_lock() {
                    Ok(()) => {
                        return Ok(BoardWriteGuard {
                            _file: file,
                            _operation: operation,
                        })
                    }
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(error)) => {
                        return Err(KanbanError::io(&path, "acquire kanban write lock", &error));
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(KanbanError::io(
                    &path,
                    "acquire kanban write lock",
                    &std::io::Error::new(std::io::ErrorKind::TimedOut, "kanban write lock is busy"),
                ));
            }
            std::thread::sleep(remaining.min(WRITE_LOCK_POLL));
        }
    }

    /// 校验 goal id 并返回唯一文件路径；id 形状不允许路径分隔符。
    pub fn goal_path(&self, goal_id: &str) -> Result<PathBuf, KanbanError> {
        validate_goal_id(goal_id).map_err(KanbanError::invalid_argument)?;
        Ok(self.kanban_dir().join(format!("{goal_id}.md")))
    }

    /// 读取一个 goal。文件缺失返回 `not_found`；解析失败返回带路径/行号的
    /// `parse_error`，且不修改文件。
    pub fn load_goal(&self, goal_id: &str) -> Result<Goal, KanbanError> {
        let path = self.goal_path(goal_id)?;
        match fs::read_to_string(&path) {
            Ok(content) => {
                let goal = parse_goal_at(&path, &content)?;
                self.verify_file_owner(&path, goal_id, &goal, &content)?;
                Ok(goal)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(
                KanbanError::not_found(format!("goal {goal_id} does not exist")).with_path(&path),
            ),
            Err(error) => Err(KanbanError::io(&path, "read goal file", &error)),
        }
    }

    /// 读取目录内全部 goal。目录不存在返回空列表；任何坏文件直接报错，不跳过。
    pub fn load_all_goals(&self) -> Result<Vec<Goal>, KanbanError> {
        let directory = self.kanban_dir();
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(KanbanError::io(&directory, "read kanban directory", &error)),
        };

        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                KanbanError::io(&directory, "read kanban directory entry", &error)
            })?;
            let path = entry.path();
            if path.extension() == Some(OsStr::new("md")) {
                paths.push(path);
            }
        }
        paths.sort();

        let mut goals = Vec::with_capacity(paths.len());
        for path in paths {
            let stem = goal_file_stem(&path)?;
            validate_goal_id(stem).map_err(|message| {
                KanbanError::parse(Some(&path), 1, format!("invalid goal file name: {message}"))
            })?;
            let content = fs::read_to_string(&path)
                .map_err(|error| KanbanError::io(&path, "read goal file", &error))?;
            let goal = parse_goal_at(&path, &content)?;
            self.verify_file_owner(&path, stem, &goal, &content)?;
            goals.push(goal);
        }
        Ok(goals)
    }

    /// 原子写入。先在内存完成渲染与结构校验，再写临时文件并 rename；任何一步失败
    /// 都不触碰原文件。
    pub fn save_goal(&self, goal: &Goal) -> Result<(), KanbanError> {
        self.save_goal_with_check(goal, &|| true)
    }

    /// 带提交边界的原子写入：`should_commit` 在 rename 前检查。返回 false 时删除
    /// 临时文件并保留原文件，用于外层 future 取消后的回滚。
    pub fn save_goal_with_check(
        &self,
        goal: &Goal,
        should_commit: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<(), KanbanError> {
        let path = self.goal_path(&goal.id)?;
        let content = render_goal(goal).map_err(|error| {
            if error.path().is_some() {
                error
            } else {
                error.with_path(&path)
            }
        })?;

        if !should_commit() {
            return Err(KanbanError::cancelled(&path));
        }
        let _guard = self.write_lock.lock();
        let Some(parent) = path.parent() else {
            return Err(KanbanError::invalid_argument(format!(
                "goal path has no parent: {}",
                path.display()
            )));
        };
        fs::create_dir_all(parent)
            .map_err(|error| KanbanError::io(parent, "create kanban directory", &error))?;
        let temporary = temporary_path(&path);
        write_atomic_with_temp_checked(&path, &content, &temporary, should_commit)
    }

    fn verify_file_owner(
        &self,
        path: &Path,
        expected_id: &str,
        goal: &Goal,
        content: &str,
    ) -> Result<(), KanbanError> {
        if goal.id == expected_id {
            return Ok(());
        }
        let line = content
            .lines()
            .position(|line| line.trim_start().starts_with("- id:"))
            .map_or(1, |index| index + 1);
        Err(KanbanError::parse(
            Some(path),
            line,
            format!(
                "goal id '{}' does not match file name '{expected_id}'",
                goal.id
            ),
        ))
    }
}

/// 取 `.md` 文件名 stem；非 UTF-8 文件名是坏文件，必须带 path 报错而不是跳过。
pub(super) fn goal_file_stem(path: &Path) -> Result<&str, KanbanError> {
    let stem = path
        .file_stem()
        .ok_or_else(|| KanbanError::parse(Some(path), 1, "invalid goal file name: missing stem"))?;
    stem.to_str()
        .ok_or_else(|| KanbanError::parse(Some(path), 1, "goal file name is not valid UTF-8"))
}

fn temporary_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("kanban.md");
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.tmp.{}.{}", std::process::id(), sequence))
}

/// 写入 `temp` 后 rename 到 `path`。测试用固定 temp 路径注入失败，验证原文件保留。
#[cfg(test)]
pub(super) fn write_atomic_with_temp(
    path: &Path,
    content: &str,
    temp: &Path,
) -> Result<(), KanbanError> {
    write_atomic_with_temp_checked(path, content, temp, &|| true)
}

fn write_atomic_with_temp_checked(
    path: &Path,
    content: &str,
    temp: &Path,
    should_commit: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), KanbanError> {
    if !should_commit() {
        return Err(KanbanError::cancelled(path));
    }
    let mut file = match OpenOptions::new().write(true).create_new(true).open(temp) {
        Ok(file) => file,
        Err(error) => {
            // 临时文件未创建，不做清理：预先存在的同名路径不属于本次写入。
            return Err(KanbanError::io(
                path,
                format!("create temporary file {}", temp.display()),
                &error,
            ));
        }
    };

    let written = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(temp);
        return Err(KanbanError::io(
            path,
            format!("write temporary file {}", temp.display()),
            &error,
        ));
    }

    // 提交边界：写入完成但 rename 前取消，则丢弃临时文件并保留原文件。
    if !should_commit() {
        let _ = fs::remove_file(temp);
        return Err(KanbanError::cancelled(path));
    }
    if let Err(error) = fs::rename(temp, path) {
        let _ = fs::remove_file(temp);
        return Err(KanbanError::io(path, "replace goal file", &error));
    }
    Ok(())
}
