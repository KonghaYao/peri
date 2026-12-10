//! 工作区看板存储：`<workspace>/.peri/kanban/<goal-id>.md`。
//!
//! 读取不自动修复；目录不存在视为空看板。写入使用同目录临时文件 + rename，
//! 写失败清理临时文件并保留原文件。同进程写入由 store 内互斥串行化。

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::kanban::parser::{parse_goal_at, render_goal};
use crate::kanban::types::{validate_goal_id, Goal, KanbanError};

const KANBAN_DIR: [&str; 2] = [".peri", "kanban"];

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 一个工作区一个 store；工具只通过本类型读写看板文件。
pub struct KanbanStore {
    workspace_root: PathBuf,
    write_lock: Mutex<()>,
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
        Self {
            workspace_root: workspace_root.into(),
            write_lock: Mutex::new(()),
        }
    }

    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    #[must_use]
    pub fn kanban_dir(&self) -> PathBuf {
        let mut directory = self.workspace_root.clone();
        for part in KANBAN_DIR {
            directory.push(part);
        }
        directory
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
            let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
                continue;
            };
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
        let path = self.goal_path(&goal.id)?;
        let content = render_goal(goal).map_err(|error| {
            if error.path().is_some() {
                error
            } else {
                error.with_path(&path)
            }
        })?;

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
        write_atomic_with_temp(&path, &content, &temporary)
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

fn temporary_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("kanban.md");
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.tmp.{}.{}", std::process::id(), sequence))
}

/// 写入 `temp` 后 rename 到 `path`。测试用固定 temp 路径注入失败，验证原文件保留。
pub(super) fn write_atomic_with_temp(
    path: &Path,
    content: &str,
    temp: &Path,
) -> Result<(), KanbanError> {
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

    if let Err(error) = fs::rename(temp, path) {
        let _ = fs::remove_file(temp);
        return Err(KanbanError::io(path, "replace goal file", &error));
    }
    Ok(())
}
