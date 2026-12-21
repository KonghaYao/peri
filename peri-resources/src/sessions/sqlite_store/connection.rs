//! SQLite 连接、只读 schema 探测、单库升级与安全错误分类。

use super::database::SqliteSessionDatabase;
use crate::sessions::DatabaseIdentityChanged;
use anyhow::{Context, Result};
use peri_acp_types::workspace::WorkspaceError;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::AssertSqlSafe;
use sqlx::Connection;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

const READ_ONLY_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const SCHEMA_OPEN_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(unix)]
pub(super) type FileIdentity = (u64, u64);
#[cfg(not(unix))]
pub(super) type FileIdentity = std::time::SystemTime;

fn file_identity(metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    metadata.created().ok()
}

// 同一个库的独立池也可能同时关闭。按文件身份分桶，避免全进程共用一把慢 I/O 锁。
fn wal_finish_lock(identity: FileIdentity) -> &'static tokio::sync::Mutex<()> {
    static LOCKS: [tokio::sync::Mutex<()>; 32] = [const { tokio::sync::Mutex::const_new(()) }; 32];
    let mut hash = DefaultHasher::new();
    identity.hash(&mut hash);
    &LOCKS[hash.finish() as usize % LOCKS.len()]
}

pub(super) const REQUIRED_THREAD_COLUMNS: &[&str] = &[
    "id",
    "title",
    "cwd",
    "created_at",
    "updated_at",
    "message_count",
    "parent_thread_id",
    "snapshot_at_message_id",
    "hidden",
    "cancel_policy",
    "config",
    "agent_status",
];
pub(super) const REQUIRED_MESSAGE_COLUMNS: &[&str] = &["thread_id", "content"];
/// v14 才有的工作快照列；只读打开按它们是否存在选择 metadata 投影。
const WORK_SNAPSHOT_COLUMNS: &[&str] = &["context_usage_tokens", "work_state"];

/// 只读 session 数据库访问的稳定失败分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyStoreErrorKind {
    DatabaseNotFound,
    DatabaseUnreadable,
    SchemaIncompatible,
    SessionNotFound,
    CorruptSessionData,
    Internal,
}

/// 只读 session 数据库错误；所有公开格式及 source chain 均不携带数据库行值或 SQL 文本。
#[derive(Debug)]
pub enum ReadOnlyThreadStoreError {
    DatabaseNotFound,
    DatabaseUnreadable,
    SchemaIncompatible,
    SessionNotFound,
    CorruptSessionData,
    Internal,
}

impl ReadOnlyThreadStoreError {
    pub(super) fn from_kind(kind: ReadOnlyStoreErrorKind) -> Self {
        match kind {
            ReadOnlyStoreErrorKind::DatabaseNotFound => Self::DatabaseNotFound,
            ReadOnlyStoreErrorKind::DatabaseUnreadable => Self::DatabaseUnreadable,
            ReadOnlyStoreErrorKind::SchemaIncompatible => Self::SchemaIncompatible,
            ReadOnlyStoreErrorKind::SessionNotFound => Self::SessionNotFound,
            ReadOnlyStoreErrorKind::CorruptSessionData => Self::CorruptSessionData,
            ReadOnlyStoreErrorKind::Internal => Self::Internal,
        }
    }

    #[must_use]
    pub fn kind(&self) -> ReadOnlyStoreErrorKind {
        match self {
            Self::DatabaseNotFound => ReadOnlyStoreErrorKind::DatabaseNotFound,
            Self::DatabaseUnreadable => ReadOnlyStoreErrorKind::DatabaseUnreadable,
            Self::SchemaIncompatible => ReadOnlyStoreErrorKind::SchemaIncompatible,
            Self::SessionNotFound => ReadOnlyStoreErrorKind::SessionNotFound,
            Self::CorruptSessionData => ReadOnlyStoreErrorKind::CorruptSessionData,
            Self::Internal => ReadOnlyStoreErrorKind::Internal,
        }
    }
}

impl std::fmt::Display for ReadOnlyThreadStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self.kind() {
            ReadOnlyStoreErrorKind::DatabaseNotFound => "session database not found",
            ReadOnlyStoreErrorKind::DatabaseUnreadable => "session database is unreadable",
            ReadOnlyStoreErrorKind::SchemaIncompatible => "session database schema is incompatible",
            ReadOnlyStoreErrorKind::SessionNotFound => "session not found",
            ReadOnlyStoreErrorKind::CorruptSessionData => "session data is corrupt",
            ReadOnlyStoreErrorKind::Internal => "internal storage error",
        };
        f.write_str(message)
    }
}

impl std::error::Error for ReadOnlyThreadStoreError {}

/// 只读 shape probe 查询失败的分类。
///
/// 只有确定性的「不是 SQLite 数据库 / 镜像损坏」才能判定 schema 不兼容；锁竞争、
/// IO 故障、`-wal`/`-shm` 不可用等瞬时或环境故障必须保持可诊断，否则一次并发
/// checkpoint 会被误报成 schema 问题。SQLite primary result code：
/// `SQLITE_CORRUPT` = 11，`SQLITE_NOTADB` = 26。
pub(super) fn classify_shape_probe_failure(error: &sqlx::Error) -> ReadOnlyThreadStoreError {
    let damaged_image = match error {
        sqlx::Error::Database(db) => matches!(db.code().as_deref(), Some("11") | Some("26")),
        _ => false,
    };
    if damaged_image {
        ReadOnlyThreadStoreError::from_kind(ReadOnlyStoreErrorKind::SchemaIncompatible)
    } else {
        ReadOnlyThreadStoreError::from_kind(ReadOnlyStoreErrorKind::DatabaseUnreadable)
    }
}

impl SqliteSessionDatabase {
    /// 打开或创建会话数据库，原地升级已知旧 schema 并保留历史数据。
    pub(super) async fn open(db_path: impl Into<PathBuf>) -> Result<Self> {
        let db_path = db_path.into();
        // 确保父目录存在
        if let Some(parent) = db_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("创建目录失败: {}", parent.display()))?;
        }
        let _schema_lock = lock_schema_open(&db_path, SCHEMA_OPEN_LOCK_TIMEOUT).await?;
        // 新库先由 SQLite 按原有权限创建空文件。建池前后必须指向同一个文件，
        // 不能把建池期间换入的库登记为本池的 WAL 收尾目标。
        if !tokio::fs::try_exists(&db_path).await? {
            sqlx::SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(&db_path)
                    .create_if_missing(true),
            )
            .await?
            .close()
            .await?;
        }
        let db_path = tokio::fs::canonicalize(&db_path).await?;
        let metadata = tokio::fs::symlink_metadata(&db_path).await?;
        anyhow::ensure!(metadata.is_file(), DatabaseIdentityChanged);
        let identity = file_identity(&metadata);
        // 在 WAL/DDL 写入前识别未知 schema；已知旧库交给事务升级。
        if metadata.len() > 0 {
            let mut probe = sqlx::SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(&db_path)
                    .read_only(true)
                    .create_if_missing(false),
            )
            .await?;
            let schema = super::schema::inspect(&mut probe).await;
            probe.close().await?;
            schema?;
            if let Some(identity) = identity {
                Self::check_writer_path(&db_path, identity).await?;
            }
        }
        let options = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(false)
            .pragma("journal_mode", "WAL")
            .pragma("synchronous", "NORMAL")
            .pragma("foreign_keys", "ON");
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        let database = Self::bind_writer(pool, db_path, identity).await?;
        if let Err(error) = database.init_schema().await {
            database.close().await;
            return Err(error);
        }
        Ok(database)
    }

    async fn bind_writer(
        pool: sqlx::SqlitePool,
        path: PathBuf,
        identity: Option<FileIdentity>,
    ) -> Result<Self> {
        let mut database = Self::new(pool, false, path);
        if let Some(identity) = identity {
            if let Err(error) = Self::check_writer_path(&database.db_path, identity).await {
                database.pool.close().await;
                return Err(error);
            }
            database.writer_identity = Some(identity);
        }
        Ok(database)
    }

    /// 关闭连接池并等待全部连接释放。
    ///
    /// `Drop` 返回时不等待连接关闭完成，最后一次连接关闭触发的 WAL checkpoint 与
    /// `-wal`/`-shm` 清理因此可能晚于 `Drop` 返回，并与并发只读打开重叠。需要确定性
    /// 收尾时调用本方法。其他池或进程仍持有连接时，侧车文件由 SQLite 留给最后的持有者。
    pub(super) async fn close(&self) {
        self.closed
            .get_or_init(|| async {
                self.pool.close().await;
                if let Some(identity) = self.writer_identity {
                    if let Err(error) = self.finish_wal(identity).await {
                        tracing::warn!(%error, "SQLite session WAL cleanup failed");
                    }
                }
            })
            .await;
    }

    /// SQLx 关池时，已借出的连接可在多个归还任务中并行关闭。若它们互持共享锁，
    /// 每个 sqlite3WalClose 都可能拿不到独占锁。只对仍有 WAL 的原库补一次串行关闭，
    /// 由 SQLite 自己决定能否 checkpoint 和清理，绝不直接删除侧车文件。
    async fn finish_wal(&self, identity: FileIdentity) -> Result<()> {
        let mut wal = self.db_path.as_os_str().to_owned();
        wal.push("-wal");
        if !tokio::fs::try_exists(&wal).await? {
            return Ok(());
        }
        let _guard = wal_finish_lock(identity).lock().await;
        if !tokio::fs::try_exists(&wal).await? {
            return Ok(());
        }
        Self::check_writer_path(&self.db_path, identity).await?;
        let mut last = sqlx::SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&self.db_path)
                .create_if_missing(false)
                .busy_timeout(Duration::ZERO),
        )
        .await?;
        let read = async {
            // 异步建连期间路径可能改变。读取页头前再核对一次，任何失败都显式关连接。
            Self::check_writer_path(&self.db_path, identity).await?;
            sqlx::query("PRAGMA user_version")
                .fetch_one(&mut last)
                .await?;
            Ok(())
        }
        .await;
        last.close().await?;
        read
    }

    async fn check_writer_path(path: &Path, identity: FileIdentity) -> Result<()> {
        let metadata = tokio::fs::symlink_metadata(path)
            .await
            .context(DatabaseIdentityChanged)?;
        anyhow::ensure!(
            file_identity(&metadata) == Some(identity),
            DatabaseIdentityChanged
        );
        Ok(())
    }

    /// 只读打开的 store 不能写入：给出可诊断的原因，而不是让 SQL 层在写入时才报
    /// 「attempt to write a readonly database」。
    pub(super) fn require_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(WorkspaceError::ReadOnlyStore.into());
        }
        Ok(())
    }

    /// 以 SQLite read-only capability 打开已存在的数据库。
    ///
    /// 该路径不创建目录、数据库或 schema，也不执行 migration。
    pub(super) async fn open_existing_read_only(
        db_path: impl AsRef<Path>,
    ) -> std::result::Result<Self, ReadOnlyThreadStoreError> {
        let db_path = db_path.as_ref();
        let metadata = tokio::fs::metadata(db_path).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ReadOnlyThreadStoreError::from_kind(ReadOnlyStoreErrorKind::DatabaseNotFound)
            } else {
                ReadOnlyThreadStoreError::from_kind(ReadOnlyStoreErrorKind::DatabaseUnreadable)
            }
        })?;
        if !metadata.is_file() {
            return Err(ReadOnlyThreadStoreError::from_kind(
                ReadOnlyStoreErrorKind::DatabaseUnreadable,
            ));
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(READ_ONLY_BUSY_TIMEOUT);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(|_| {
                ReadOnlyThreadStoreError::from_kind(ReadOnlyStoreErrorKind::DatabaseUnreadable)
            })?;
        let mut store = Self::new(pool, true, db_path.to_path_buf());
        if !store.probe_load_meta_shape().await? {
            store.use_legacy_meta_columns();
        }
        Ok(store)
    }

    /// 校验只读库具备读取所需的列；返回 `threads` 是否已带 v14 的两列工作快照。
    async fn probe_load_meta_shape(&self) -> std::result::Result<bool, ReadOnlyThreadStoreError> {
        let mut has_work_snapshot = false;
        for (table, required) in [
            ("threads", REQUIRED_THREAD_COLUMNS),
            ("messages", REQUIRED_MESSAGE_COLUMNS),
        ] {
            let rows: Vec<(String,)> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT name FROM pragma_table_info('{table}')"
            )))
            .fetch_all(&self.pool)
            .await
            .map_err(|error| classify_shape_probe_failure(&error))?;
            let actual: HashSet<String> = rows.into_iter().map(|(name,)| name).collect();
            if !required.iter().all(|column| actual.contains(*column)) {
                return Err(ReadOnlyThreadStoreError::from_kind(
                    ReadOnlyStoreErrorKind::SchemaIncompatible,
                ));
            }
            if table == "threads" {
                has_work_snapshot = WORK_SNAPSHOT_COLUMNS
                    .iter()
                    .all(|column| actual.contains(*column));
            }
        }
        Ok(has_work_snapshot)
    }

    /// 默认数据库位置 `~/.peri/threads/threads.db`；不创建目录、数据库或连接。
    pub(crate) fn default_database_path() -> Result<PathBuf> {
        super::super::default_database_path().context("无法获取 home 目录")
    }
}

async fn schema_lock_path(path: &Path) -> Result<PathBuf> {
    let canonical = if tokio::fs::try_exists(path).await? {
        tokio::fs::canonicalize(path).await?
    } else {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        tokio::fs::canonicalize(parent)
            .await?
            .join(path.file_name().context("database filename missing")?)
    };
    let mut lock_path = canonical.into_os_string();
    lock_path.push(".schema-lock");
    Ok(lock_path.into())
}

async fn lock_schema_open(path: &Path, budget: Duration) -> Result<std::fs::File> {
    let lock_path = schema_lock_path(path).await?;
    let mut file = tokio::task::spawn_blocking(move || {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)
    })
    .await??;
    let deadline = peri_time::monotonic_now() + budget;
    loop {
        let (attempted_file, result) = tokio::task::spawn_blocking(move || {
            let result = file.try_lock();
            (file, result)
        })
        .await?;
        file = attempted_file;
        match result {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(peri_time::monotonic_now());
                if remaining.is_zero() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "session database initialization is busy",
                    )
                    .into());
                }
                peri_time::sleep(remaining.min(Duration::from_millis(10))).await;
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
#[path = "connection_open_test.rs"]
mod open_tests;
