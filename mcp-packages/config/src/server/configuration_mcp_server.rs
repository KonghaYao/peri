use super::Write as _;
use super::{
    io, Arc, ConfigurationErrorKind, ConfigurationFailure, ConfigurationPaths,
    ConfigurationRequest, ConfigurationResponse, ConfigurationValue, CustomRequest, CustomResult,
    DefaultHasher, ErrorData, FileExt, Implementation, Mutex, MutexGuard, Path, PathBuf,
    RequestContext, RoleServer, ServerCapabilities, ServerConfig, ServerHandler, Uuid,
    CONFIGURATION_METHOD,
};

pub(super) static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub(super) struct WriteLockGuard {
    pub(super) _process: MutexGuard<'static, ()>,
    pub(super) _file: std::fs::File,
}

#[derive(Clone, Default, Debug)]
pub struct ConfigurationMcpServer {
    pub(super) global_path: Arc<Mutex<Option<PathBuf>>>,
}

impl ConfigurationMcpServer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn execute(&self, request: ConfigurationRequest) -> io::Result<ConfigurationValue> {
        match request {
            ConfigurationRequest::ReadText { path } => {
                std::fs::read_to_string(path).map(ConfigurationValue::Text)
            }
            ConfigurationRequest::ReadEnvironment { name } => {
                if name.is_empty() || name.contains(['=', '\0']) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid configuration environment variable name",
                    ));
                }
                match std::env::var(name) {
                    Ok(value) => Ok(ConfigurationValue::Environment(Some(value))),
                    Err(std::env::VarError::NotPresent) => {
                        Ok(ConfigurationValue::Environment(None))
                    }
                    Err(std::env::VarError::NotUnicode(_)) => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "configuration environment variable is not valid Unicode",
                    )),
                }
            }
            ConfigurationRequest::WriteTextAtomic { path, content } => {
                let _guard = write_lock(&path)?;
                write_atomic_locked(&path, &content)?;
                Ok(ConfigurationValue::Written)
            }
            ConfigurationRequest::WriteTextIfUnchanged {
                path,
                expected,
                content,
            } => {
                // 对 CAS，另一写者长期占用与版本失配一样，都没有取得提交权。
                // 沿用已有冲突响应；无条件写入及其他 I/O 错误仍按错误返回。
                let _guard = match write_lock(&path) {
                    Ok(guard) => guard,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        return Ok(ConfigurationValue::Bool(false));
                    }
                    Err(error) => return Err(error),
                };
                let current = match std::fs::read(&path) {
                    Ok(current) => Some(current),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error),
                };
                if current.as_deref() != expected.as_deref().map(str::as_bytes) {
                    return Ok(ConfigurationValue::Bool(false));
                }
                write_atomic_locked(&path, &content)?;
                Ok(ConfigurationValue::Bool(true))
            }
            ConfigurationRequest::Exists { path } => {
                path.try_exists().map(ConfigurationValue::Bool)
            }
            ConfigurationRequest::SameFile { first, second } => {
                // Even identical path strings have no file identity when the file is absent.
                // Resolve both through the provider so a missing configuration source cannot
                // be mistaken for an existing layer during bootstrap.
                let first = canonical_path(&first)?;
                let second = canonical_path(&second)?;
                let same = first.is_some() && first == second;
                Ok(ConfigurationValue::Bool(same))
            }
            ConfigurationRequest::Canonicalize { path } => {
                canonical_path(&path).map(ConfigurationValue::CanonicalPath)
            }
            ConfigurationRequest::Paths => {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .or_else(dirs::home_dir);
                let global_settings = self
                    .global_path
                    .lock()
                    .expect("configuration write state must remain consistent after a panic")
                    .clone()
                    .unwrap_or_else(|| {
                        home.clone()
                            .unwrap_or_else(|| PathBuf::from("."))
                            .join(".peri/settings.json")
                    });
                Ok(ConfigurationValue::Paths(ConfigurationPaths {
                    home,
                    cwd: std::env::current_dir().ok(),
                    global_settings,
                }))
            }
            ConfigurationRequest::SetGlobalPath { path } => {
                let path = path.map(|path| {
                    if path.is_relative() {
                        std::env::current_dir()
                            .map(|cwd| cwd.join(&path))
                            .unwrap_or(path)
                    } else {
                        path
                    }
                });
                *self
                    .global_path
                    .lock()
                    .expect("configuration write state must remain consistent after a panic") =
                    path;
                Ok(ConfigurationValue::Written)
            }
        }
    }
}

impl ServerHandler for ConfigurationMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::default()).with_server_info(Implementation::new(
            "peri-config-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        if request.method != CONFIGURATION_METHOD {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode::METHOD_NOT_FOUND,
                request.method,
                None,
            ));
        }
        let request: ConfigurationRequest =
            serde_json::from_value(request.params.ok_or_else(|| {
                ErrorData::invalid_params("configuration operation required", None)
            })?)
            .map_err(|error| {
                ErrorData::invalid_params(format!("invalid configuration operation: {error}"), None)
            })?;
        let server = self.clone();
        let result = tokio::select! {
            biased;
            _ = context.ct.cancelled() => return Err(ErrorData::internal_error("configuration request cancelled", None)),
            result = tokio::task::spawn_blocking(move || server.execute(request)) => result
                .map_err(|error| ErrorData::internal_error(format!("configuration operation failed: {error}"), None))?,
        };
        let response: ConfigurationResponse = result.map_err(failure);
        let value = serde_json::to_value(response).map_err(|error| {
            ErrorData::internal_error(
                format!("configuration response encoding failed: {error}"),
                None,
            )
        })?;
        Ok(CustomResult::new(value))
    }
}

/// 跨进程写锁的最长等待。锁被其他 Peri 进程占用时宁可返回冲突，也不能让
/// 数据面线程永久阻塞（TUI 的配置读取会一起挂住）。
const WRITE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) fn write_lock(path: &Path) -> io::Result<WriteLockGuard> {
    write_lock_with_wait(path, WRITE_LOCK_WAIT)
}

fn write_lock_with_wait(path: &Path, wait: std::time::Duration) -> io::Result<WriteLockGuard> {
    let deadline = std::time::Instant::now() + wait;
    let lock_path = write_lock_path(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock_file = options.open(lock_path)?;
    loop {
        // 两层锁共享一个截止时间。等待其他进程时释放进程内锁，避免阻塞无关路径。
        match WRITE_LOCK.try_lock() {
            Ok(guard) => match FileExt::try_lock(&lock_file) {
                Ok(()) => {
                    return Ok(WriteLockGuard {
                        _process: guard,
                        _file: lock_file,
                    })
                }
                Err(fs4::TryLockError::WouldBlock) => {}
                Err(fs4::TryLockError::Error(error)) => return Err(error),
            },
            Err(std::sync::TryLockError::WouldBlock) => {}
            Err(std::sync::TryLockError::Poisoned(_)) => {
                panic!("configuration write state must remain consistent after a panic");
            }
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(10)));
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "configuration write lock is busy",
            ));
        }
    }
}

fn write_lock_path(path: &Path) -> io::Result<PathBuf> {
    use std::hash::{Hash, Hasher};
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let canonical_parent = std::fs::canonicalize(parent)?;
    let filename = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "configuration file path required",
        )
    })?;
    let lock_target = canonical_parent.join(filename);
    let mut hasher = DefaultHasher::new();
    lock_target.hash(&mut hasher);
    Ok(std::env::temp_dir().join(format!("peri-config-{:016x}.lock", hasher.finish())))
}

pub(super) fn write_atomic_locked(path: &Path, content: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = parent.join(format!(".peri-config-{}.tmp", Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let outcome = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        if let Ok(metadata) = std::fs::metadata(path) {
            std::fs::set_permissions(&temporary, metadata.permissions())?;
        }
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

pub(super) fn failure(error: io::Error) -> ConfigurationFailure {
    let kind = match error.kind() {
        io::ErrorKind::NotFound => ConfigurationErrorKind::NotFound,
        io::ErrorKind::PermissionDenied => ConfigurationErrorKind::PermissionDenied,
        io::ErrorKind::AlreadyExists => ConfigurationErrorKind::AlreadyExists,
        io::ErrorKind::InvalidInput => ConfigurationErrorKind::InvalidInput,
        io::ErrorKind::InvalidData => ConfigurationErrorKind::InvalidData,
        io::ErrorKind::TimedOut => ConfigurationErrorKind::TimedOut,
        _ => ConfigurationErrorKind::Other,
    };
    let mut message = error.to_string();
    let mut cause = std::error::Error::source(&error);
    for _ in 1..16 {
        let Some(source) = cause else { break };
        message.push_str(&format!("\nCaused by: {source}"));
        cause = source.source();
    }
    if cause.is_some() {
        message.push_str("\n[Cause chain truncated after 16 levels]");
    }
    if matches!(kind, ConfigurationErrorKind::NotFound) {
        tracing::debug!(diagnostic = %message, "configuration operation: not found");
    } else {
        tracing::warn!(diagnostic = %message, "configuration operation failed");
    }
    ConfigurationFailure { kind, message }
}

pub(super) fn canonical_path(path: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod write_lock_test {
    use super::*;

    #[test]
    fn process_contention_respects_the_same_deadline_and_releases_cleanly() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.json");
        let held = write_lock(&target).unwrap();
        let path = target.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = write_lock_with_wait(&path, Duration::from_millis(50));
            send.send(result.err().map(|e| e.kind())).unwrap();
        });
        let result = receive.recv_timeout(Duration::from_secs(1));
        drop(held);
        worker.join().unwrap();
        assert_eq!(result.unwrap(), Some(io::ErrorKind::WouldBlock));
        drop(write_lock(&target).expect("retry after release"));
        let _ = std::fs::remove_file(write_lock_path(&target).unwrap());
    }

    #[test]
    fn busy_cas_reports_conflict_without_changing_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "old").unwrap();
        let lock_path = write_lock_path(&path).unwrap();
        let held = std::fs::File::create(&lock_path).unwrap();
        FileExt::lock(&held).unwrap();
        let client = crate::ConfigurationClient::local().unwrap();
        let written = client
            .write_text_if_unchanged(&path, Some("old"), "new")
            .unwrap();
        assert!(!written);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        drop(held);
        assert!(client
            .write_text_if_unchanged(&path, Some("old"), "new")
            .unwrap());
        let _ = std::fs::remove_file(lock_path);
    }

    #[test]
    fn a_held_file_lock_times_out_instead_of_blocking_forever() {
        let dir = std::env::temp_dir().join(format!("peri-config-lock-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let target = dir.join("settings.json");
        let lock_path = write_lock_path(&target).expect("lock path");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock file");
        FileExt::lock(&held).expect("hold lock");

        let started = std::time::Instant::now();
        let error = match write_lock_with_wait(&target, std::time::Duration::from_millis(50)) {
            Ok(_) => panic!("held lock must time out"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert!(started.elapsed() >= std::time::Duration::from_millis(50));

        FileExt::unlock(&held).expect("release lock");
        let _ = std::fs::remove_file(&lock_path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
