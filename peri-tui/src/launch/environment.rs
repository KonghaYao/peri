//! Shared startup environment for interactive Peri executables.

use std::path::PathBuf;

use peri_acp_types::session_store::{SessionStoreDeployment, SessionStoreLocator};

/// Load settings for this workspace and export the actual local database to MCP children.
///
/// # Safety
/// Call from the single-threaded executable entry point, before starting any workers.
pub unsafe fn init_tui_environment(deployment: &SessionStoreDeployment) {
    // SAFETY: The caller owns the process environment throughout startup.
    unsafe {
        inject_settings_env();
        export_session_db_path(deployment);
    }
}

/// Preserve process > workspace > global Peri > Claude precedence.
///
/// # Safety
/// The process must still be single-threaded.
pub unsafe fn inject_settings_env() {
    const PATHS: &[&[&str]] = &[&["config", "env"], &["env"]];
    // SAFETY: The caller has not started any workers.
    unsafe {
        if let Some(path) = crate::config::workspace_config_path() {
            inject_env_from_file(&path, PATHS);
        }
        inject_env_from_file(&crate::config::config_path(), PATHS);
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        inject_env_from_file(&home.join(".claude/settings.json"), &[&["env"]]);
    }
}

/// 从指定 JSON 文件按优先级路径数组提取 env 字段并注入进程环境变量。
///
/// `env_paths` 每个元素是一个 JSON 路径段数组，如 `["config", "env"]` 表示 `json.config.env`。
/// 按数组顺序尝试，首次命中即停止。未命中任何路径则无操作。
///
/// # Safety
/// The process must still be single-threaded.
pub unsafe fn inject_env_from_file(path: &std::path::Path, env_paths: &[&[&str]]) {
    if !path.exists() {
        return;
    }

    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };

    let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) else {
        return;
    };

    for segments in env_paths {
        let mut current = &json;
        for seg in *segments {
            current = match current.get(*seg) {
                Some(v) => v,
                None => {
                    current = &serde_json::Value::Null;
                    break;
                }
            };
        }
        if let Some(env_map) = current.as_object() {
            // SAFETY: Follows the caller's single-threaded startup requirement.
            unsafe { inject_env_map(env_map) };
            return;
        }
    }
}

/// 遍历 env map 注入进程环境变量，仅在变量未设置时写入
///
/// # Safety
/// The process must still be single-threaded.
pub unsafe fn inject_env_map(env_map: &serde_json::Map<String, serde_json::Value>) {
    for (key, value) in env_map {
        if let Some(value_str) = value.as_str()
            && std::env::var(key).is_err()
        {
            // SAFETY: Startup calls this before creating a runtime; tests execute one isolated fixture per process.
            unsafe {
                std::env::set_var(key, value_str);
            }
        }
    }
}

/// 本机会话库的绝对路径；远程或待解析 locator 不猜路径。
pub fn local_session_db_path(deployment: &SessionStoreDeployment) -> Option<PathBuf> {
    match deployment.locator() {
        SessionStoreLocator::Default => {
            dirs::home_dir().map(|home| home.join(".peri").join("threads").join("threads.db"))
        }
        SessionStoreLocator::LocalPath(path) if path.is_absolute() => Some(path.clone()),
        SessionStoreLocator::LocalPath(path) => {
            std::env::current_dir().ok().map(|cwd| cwd.join(path))
        }
        SessionStoreLocator::Locator(_) => None,
    }
}

/// 在启动 TUI / print / ACP 子进程之前导出本机会话库路径，供 hooks 与插件 MCP 继承。
///
/// 以本次入口解析出的本机库为准（覆盖进程内已有同名变量）；远程/待解析 locator
/// 没有确定的本地路径，不设置。
///
/// # Safety
/// The process must still be single-threaded.
pub unsafe fn export_session_db_path(deployment: &SessionStoreDeployment) {
    if let Some(path) = local_session_db_path(deployment) {
        // SAFETY: 设置点位于 main 启动路径，尚未创建并发读取环境的线程或子进程。
        unsafe { std::env::set_var("PERI_DB_PATH", path) }
    }
}
