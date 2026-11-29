use super::{Component, Path, PathBuf};

/// 统一路径解析：相对路径基于 cwd，绝对路径直接使用。
///
/// 通过 `canonicalize` 解析 `..`、`.`、symlinks，使 HITL 审批时显示真实路径，
/// 防止路径遍历攻击被用户忽略。对于尚不存在的文件，逐组件解析已有祖先并保留缺失后缀。
#[must_use]
pub fn resolve_path(cwd: &str, file_path: &str) -> PathBuf {
    let raw = if Path::new(file_path).is_absolute() {
        Path::new(file_path).to_path_buf()
    } else {
        Path::new(cwd).join(file_path)
    };
    // 路径已存在：完整 canonicalize（解析 symlinks + ..）
    if raw.exists() {
        return raw.canonicalize().unwrap_or(raw);
    }
    // 路径不存在：逐组件解析已有祖先，先跟随链接再处理 ..，保留缺失后缀。
    let mut resolved = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => {
                resolved.push(other.as_os_str());
                if let Ok(canonical) = resolved.canonicalize() {
                    resolved = canonical;
                }
            }
        }
    }
    resolved
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspacePathError {
    #[error("path is outside the workspace root {}; use a relative path such as \"hello.txt\"", root.display())]
    Outside { root: PathBuf },
    #[error("cannot resolve path within the workspace root {}; use a relative path such as \"hello.txt\"", root.display())]
    Unresolved {
        root: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// 只在显式开启隔离时校验规范化后的路径，默认保持历史行为。
pub(crate) fn resolve_path_with_policy(
    cwd: &str,
    file_path: &str,
    confined: bool,
) -> Result<PathBuf, WorkspacePathError> {
    use std::io::ErrorKind::NotFound;

    if !confined {
        return Ok(resolve_path(cwd, file_path));
    }
    let root = Path::new(cwd)
        .canonicalize()
        .map_err(|source| WorkspacePathError::Unresolved {
            root: PathBuf::from(cwd),
            source,
        })?;
    let raw = root.join(file_path);
    let normalized = raw
        .canonicalize()
        .or_else(|error| match error.kind() {
            NotFound if raw.is_absolute() => normalize_missing_path(&raw),
            _ => Err(error),
        })
        .map_err(|source| WorkspacePathError::Unresolved {
            root: root.clone(),
            source,
        })?;
    if !normalized.starts_with(&root) {
        return Err(WorkspacePathError::Outside { root });
    }
    Ok(normalized)
}

fn normalize_missing_path(raw: &Path) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind::NotFound;

    let mut resolved = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::Normal(name) => {
                resolved.push(name);
                match resolved.canonicalize() {
                    Ok(canonical) => resolved = canonical,
                    Err(error) if error.kind() == NotFound => match resolved.symlink_metadata() {
                        Err(missing) if missing.kind() == NotFound => {}
                        // 失效链接不是缺失后缀；不能留下未解析的链接供后续文件操作使用。
                        Ok(_) => return Err(error),
                        Err(error) => return Err(error),
                    },
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok(resolved)
}

/// 将输入字符串解析为 JSON Value，失败时原样返回为字符串
pub async fn parse_json_input(input: &str) -> serde_json::Value {
    serde_json::from_str(input).unwrap_or(serde_json::Value::String(input.to_string()))
}

/// 递归扫描时跳过的目录名
pub(crate) fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        "node_modules"
            | ".git"
            | "dist"
            | "build"
            | ".next"
            | ".turbo"
            | "coverage"
            | ".nyc_output"
            | "temp"
            | ".cache"
            | "vendor"
            | "venv"
            | "__pycache__"
            | "target"
            | "out"
            | ".output"
            | "worktrees"
    )
}

/// A dropped RPC must also stop blocking searches at their next checkpoint.
pub(crate) struct SearchCancellation(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for SearchCancellation {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
