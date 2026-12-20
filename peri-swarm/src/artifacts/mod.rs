//! Session artifact service: explicit uploads, metadata persistence, live size
//! projection and conditional byte streaming.
//!
//! The official API (`SessionArtifactResource`) describes artifacts published
//! by a completed hosted turn. Peri has no such publishing turn; an artifact is
//! created only by the internal MCP tool `upload_artifact`
//! (`POST /v1/internal/artifacts/mcp`), which reads a file from the session
//! workspace using the arguments `path`, `name`, `source`, `metadata` and
//! `idempotency_key`:
//!
//! - `name` defaults to the uploaded file basename (1..=255 bytes), `source`
//!   defaults to `upload`, `metadata` is an optional JSON object, and optional
//!   `idempotency_key` adds replay/conflict semantics on
//!   `(logical_id, idempotency_key)` (official spec defines none for artifacts);
//! - the streamed file is written to a staging file while SHA-256 is computed,
//!   then copied to a content-addressed blob and recorded in `swarm_artifacts`.
//!
//! The public REST surface is list
//! (`GET /v1/agents/sessions/{logical_id}/artifacts`), retrieve
//! (`GET /v1/agents/sessions/{logical_id}/artifacts/{artifact_id}`), delete
//! (`DELETE /v1/agents/sessions/{logical_id}/artifacts/{artifact_id}`) and
//! content (`GET /v1/agents/sessions/{logical_id}/artifacts/{artifact_id}/content`);
//! there is no upload route (`POST` returns `405 method_not_allowed`).
//!
//! PostgreSQL stores only the approved nine columns. Size is read from the
//! live blob store; ETag is the stored SHA-256; `turn_id` is empty, `path` is
//! the artifact name and `environment_id` is the owning session's environment
//! id (empty when the session runs without a hosted environment).

pub mod blob;
pub mod mcp;

pub use blob::{
    empty_blob_stream, parse_range, ArtifactBlobStore, BlobError, BlobInitError, BlobRange,
    BlobStat, BlobStream, OpenDalBlobs,
};
pub use mcp::{ArtifactMcpClaims, ArtifactMcpKey, ArtifactMcpToken, ArtifactTokenError};

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::domain::{
    ArtifactRow, ArtifactsWindow, LogicalId, OfficialArtifact, OfficialArtifactDeleted,
    OfficialArtifactList, SwarmError, ARTIFACT_ID_PREFIX, ARTIFACT_OBJECT, DEFAULT_ARTIFACT_SOURCE,
    MAX_ARTIFACT_IDEMPOTENCY_KEY_CHARS, MAX_ARTIFACT_METADATA_BYTES, MAX_ARTIFACT_NAME_BYTES,
    MAX_ARTIFACT_SOURCE_CHARS,
};
use crate::store::{ArtifactStore, StoreError, SwarmSessionRow, SwarmStore};

use blob::cas_key;

/// Service tuning derived from [`crate::config::ArtifactsConfig`].
#[derive(Clone, Debug)]
pub struct ArtifactOptions {
    pub staging_dir: PathBuf,
    pub max_file_bytes: u64,
    pub read_concurrency: u32,
    pub io_timeout: Duration,
}

impl ArtifactOptions {
    #[must_use]
    pub fn from_config(config: &crate::config::ArtifactsConfig) -> Self {
        Self {
            staging_dir: config.staging_dir.clone(),
            max_file_bytes: config.max_file_bytes,
            read_concurrency: config.read_concurrency,
            io_timeout: config.io_timeout,
        }
    }
}

/// Validated `upload_artifact` arguments. The file body is streamed separately.
#[derive(Clone, Debug)]
pub struct ArtifactUpload {
    pub name: String,
    pub source: String,
    pub metadata: Map<String, Value>,
    pub idempotency_key: Option<String>,
}

impl ArtifactUpload {
    #[must_use]
    pub fn new(
        name: String,
        source: Option<String>,
        metadata: Map<String, Value>,
        idempotency_key: Option<String>,
    ) -> Self {
        Self {
            name,
            source: source.unwrap_or_else(|| DEFAULT_ARTIFACT_SOURCE.to_owned()),
            metadata,
            idempotency_key,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), SwarmError> {
        if self.name.is_empty()
            || self.name.len() > MAX_ARTIFACT_NAME_BYTES
            || self.name.chars().any(char::is_control)
        {
            return Err(SwarmError::invalid_input(
                "artifact name must be 1..=255 visible characters",
            )
            .with_details(serde_json::json!({ "field": "name" })));
        }
        if self.source.is_empty()
            || self.source.chars().count() > MAX_ARTIFACT_SOURCE_CHARS
            || self.source.chars().any(char::is_control)
        {
            return Err(SwarmError::invalid_input(
                "artifact source must be 1..=64 characters without control characters",
            )
            .with_details(serde_json::json!({ "field": "source" })));
        }
        if let Some(key) = self.idempotency_key.as_deref() {
            if key.is_empty()
                || key.chars().count() > MAX_ARTIFACT_IDEMPOTENCY_KEY_CHARS
                || key.chars().any(char::is_control)
            {
                return Err(SwarmError::invalid_input(
                    "idempotency_key must be 1..=128 characters",
                )
                .with_details(serde_json::json!({ "field": "idempotency_key" })));
            }
        }
        if metadata_has_nul(&self.metadata) {
            return Err(
                SwarmError::invalid_input("artifact metadata must not contain NUL")
                    .with_details(serde_json::json!({ "field": "metadata" })),
            );
        }
        let metadata_bytes = serde_json::to_vec(&self.metadata)
            .map_err(|_| SwarmError::invalid_input("artifact metadata must be valid JSON"))?;
        if metadata_bytes.len() > MAX_ARTIFACT_METADATA_BYTES {
            return Err(SwarmError::invalid_input("artifact metadata is too large")
                .with_details(serde_json::json!({ "field": "metadata" })));
        }
        Ok(())
    }

    /// Whether an existing row carries the same caller definition. The content
    /// hash is compared separately once the body has been read.
    fn definition_matches(&self, row: &ArtifactRow) -> bool {
        row.name == self.name && row.source == self.source && row.metadata == self.metadata
    }
}

// PostgreSQL JSONB cannot represent U+0000, including in nested keys.
fn metadata_has_nul(map: &Map<String, Value>) -> bool {
    fn contains_nul(value: &Value) -> bool {
        match value {
            Value::String(s) => s.contains('\0'),
            Value::Array(values) => values.iter().any(contains_nul),
            Value::Object(map) => metadata_has_nul(map),
            _ => false,
        }
    }
    map.iter()
        .any(|(key, value)| key.contains('\0') || contains_nul(value))
}

/// Output of one upload: the public projection plus whether this call replayed
/// an earlier artifact (`200`) or created a new one (`201`).
#[derive(Clone, Debug)]
pub struct UploadOutcome {
    pub artifact: OfficialArtifact,
    pub replayed: bool,
}

/// Live metadata for conditional and ranged content reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtifactHead {
    pub sha256: String,
    pub size: u64,
}

pub struct ArtifactService {
    store: Arc<dyn SwarmStore>,
    blobs: Arc<dyn ArtifactBlobStore>,
    staging_dir: PathBuf,
    max_file_bytes: u64,
    read_concurrency: usize,
    // Leave room in the eight-connection state pool for hosted binding
    // lookups and other requests while workspace reads hold row locks.
    workspace_reads: tokio::sync::Semaphore,
    io_timeout: Duration,
}

impl std::fmt::Debug for ArtifactService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArtifactService")
            .field("staging_dir", &self.staging_dir)
            .field("max_file_bytes", &self.max_file_bytes)
            .field("read_concurrency", &self.read_concurrency)
            .field("io_timeout", &self.io_timeout)
            .finish_non_exhaustive()
    }
}

impl ArtifactService {
    #[must_use]
    pub fn new(
        store: Arc<dyn SwarmStore>,
        blobs: Arc<dyn ArtifactBlobStore>,
        options: ArtifactOptions,
    ) -> Self {
        Self {
            store,
            blobs,
            staging_dir: options.staging_dir,
            max_file_bytes: options.max_file_bytes,
            read_concurrency: usize::try_from(options.read_concurrency)
                .unwrap_or(usize::MAX)
                .max(1),
            workspace_reads: tokio::sync::Semaphore::new(4),
            io_timeout: options.io_timeout,
        }
    }

    fn artifact_store(&self, operation: &'static str) -> Result<&dyn ArtifactStore, SwarmError> {
        self.store.swarm_artifacts().map_err(|error| {
            tracing::warn!(operation, error = %error, "artifact metadata store port is unavailable");
            SwarmError::storage_unavailable(operation).with_source(error)
        })
    }

    async fn require_session(
        &self,
        logical_id: &LogicalId,
        operation: &'static str,
    ) -> Result<SwarmSessionRow, SwarmError> {
        self.store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_error(operation, error))?
            .ok_or_else(|| SwarmError::unknown_agent(logical_id.as_str()))
    }

    /// Session row for the internal MCP workspace file reader. The caller
    /// only needs `cwd` and the environment kind; the rest stays hidden.
    pub(crate) async fn session_row(
        &self,
        logical_id: &LogicalId,
    ) -> Result<SwarmSessionRow, SwarmError> {
        self.require_session(logical_id, "upload_artifact").await
    }

    async fn require_row(
        &self,
        logical_id: &LogicalId,
        artifact_id: &str,
        operation: &'static str,
    ) -> Result<ArtifactRow, SwarmError> {
        self.artifact_store(operation)?
            .get_artifact(logical_id.as_str(), artifact_id)
            .await
            .map_err(|error| store_error(operation, error))?
            .ok_or_else(SwarmError::unknown_artifact)
    }

    async fn timed<T>(
        &self,
        operation: &'static str,
        future: impl std::future::Future<Output = Result<T, BlobError>>,
    ) -> Result<T, SwarmError> {
        match tokio::time::timeout(self.io_timeout, future).await {
            Ok(result) => result.map_err(|error| blob_error(operation, error)),
            Err(_) => {
                tracing::warn!(
                    operation,
                    timeout_ms = self.io_timeout.as_millis() as u64,
                    "artifact blob operation timed out"
                );
                Err(SwarmError::storage_unavailable(operation))
            }
        }
    }

    async fn blob_size(&self, sha256: &str, operation: &'static str) -> Result<u64, SwarmError> {
        let key = cas_key(sha256).ok_or_else(|| {
            tracing::warn!(
                operation,
                "stored artifact sha256 is not a valid content key"
            );
            SwarmError::storage_unavailable(operation)
        })?;
        let stat = self.timed(operation, self.blobs.stat(&key)).await?;
        Ok(stat.size)
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, SwarmError> {
        match tokio::time::timeout(self.io_timeout, self.blobs.stat(key)).await {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(BlobError::NotFound)) => Ok(false),
            Ok(Err(error)) => Err(blob_error("stat_artifact", error)),
            Err(_) => {
                tracing::warn!(
                    timeout_ms = self.io_timeout.as_millis() as u64,
                    "artifact blob stat timed out"
                );
                Err(SwarmError::storage_unavailable("stat_artifact"))
            }
        }
    }

    /// `GET .../artifacts`: one `(created_at, artifact_id)` keyset page.
    pub async fn list(
        &self,
        logical_id: &LogicalId,
        window: &ArtifactsWindow,
    ) -> Result<OfficialArtifactList, SwarmError> {
        if window.limit == 0 || window.limit > ArtifactsWindow::MAX_LIMIT {
            return Err(SwarmError::invalid_query(format!(
                "limit must be within 1..={}",
                ArtifactsWindow::MAX_LIMIT
            )));
        }
        let session = self.require_session(logical_id, "list_artifacts").await?;
        let environment_id = environment_id(&session);
        if let Some(filter) = window.environment_id.as_deref() {
            // The environment is a session property, not a row column. A filter
            // for another environment selects no artifacts.
            if filter != environment_id {
                return Ok(OfficialArtifactList::empty());
            }
        }
        let store = self.artifact_store("list_artifacts")?;
        if let Some(after) = window.after.as_deref() {
            let exists = store
                .get_artifact(logical_id.as_str(), after)
                .await
                .map_err(|error| store_error("get_artifact", error))?
                .is_some();
            if !exists {
                return Err(SwarmError::invalid_query(
                    "after must name an artifact of this session",
                )
                .with_details(serde_json::json!({ "field": "after", "received": after })));
            }
        }
        let mut rows = store
            .list_artifacts(logical_id.as_str(), window)
            .await
            .map_err(|error| store_error("list_artifacts", error))?;
        let probe = rows.len();
        rows.truncate(window.limit as usize);
        let has_more = probe > rows.len();

        let this = self;
        let session_ref = &session;
        let mut stream = futures::stream::iter(rows.into_iter().map(|row| async move {
            let size = this.blob_size(&row.sha256, "stat_artifact").await?;
            project(session_ref, row, size)
        }))
        .buffered(self.read_concurrency);
        let mut data = Vec::new();
        while let Some(result) = stream.next().await {
            data.push(result?);
        }
        Ok(OfficialArtifactList::new(data, has_more))
    }

    /// `GET .../artifacts/{artifact_id}` with the live blob size.
    pub async fn get(
        &self,
        logical_id: &LogicalId,
        artifact_id: &str,
    ) -> Result<OfficialArtifact, SwarmError> {
        let session = self.require_session(logical_id, "get_artifact").await?;
        let row = self
            .require_row(logical_id, artifact_id, "get_artifact")
            .await?;
        let size = self.blob_size(&row.sha256, "stat_artifact").await?;
        project(&session, row, size)
    }

    /// Metadata for `GET .../content`: stored SHA-256 and live blob size.
    pub async fn content_head(
        &self,
        logical_id: &LogicalId,
        artifact_id: &str,
    ) -> Result<ArtifactHead, SwarmError> {
        let _session = self
            .require_session(logical_id, "get_artifact_content")
            .await?;
        let row = self
            .require_row(logical_id, artifact_id, "get_artifact_content")
            .await?;
        let size = self.blob_size(&row.sha256, "stat_artifact").await?;
        Ok(ArtifactHead {
            sha256: row.sha256,
            size,
        })
    }

    /// Open the blob body for a full read (`None`) or a resolved byte window.
    pub async fn open_content(
        &self,
        logical_id: &LogicalId,
        artifact_id: &str,
        range: Option<BlobRange>,
    ) -> Result<BlobStream, SwarmError> {
        let _session = self
            .require_session(logical_id, "get_artifact_content")
            .await?;
        let row = self
            .require_row(logical_id, artifact_id, "get_artifact_content")
            .await?;
        let key = cas_key(&row.sha256).ok_or_else(|| {
            tracing::warn!(
                operation = "get_artifact_content",
                "stored artifact sha256 is not a valid content key"
            );
            SwarmError::storage_unavailable("get_artifact_content")
        })?;
        self.timed("open_artifact", self.blobs.open(&key, range))
            .await
    }

    /// `DELETE .../artifacts/{artifact_id}`. The blob is content-addressed and
    /// may back other rows, so only the metadata row is removed.
    pub async fn delete(
        &self,
        logical_id: &LogicalId,
        artifact_id: &str,
    ) -> Result<OfficialArtifactDeleted, SwarmError> {
        let _session = self.require_session(logical_id, "delete_artifact").await?;
        let deleted = self
            .artifact_store("delete_artifact")?
            .delete_artifact(logical_id.as_str(), artifact_id)
            .await
            .map_err(|error| store_error("delete_artifact", error))?;
        if !deleted {
            return Err(SwarmError::unknown_artifact());
        }
        Ok(OfficialArtifactDeleted::new(artifact_id))
    }

    /// `upload_artifact`: stream the file to staging, hash it, ensure the
    /// content-addressed blob exists and insert the metadata row.
    pub async fn upload(
        &self,
        logical_id: &LogicalId,
        upload: &ArtifactUpload,
        chunks: impl Stream<Item = Result<Bytes, std::io::Error>> + Send,
    ) -> Result<UploadOutcome, SwarmError> {
        upload.validate()?;
        let session = self.require_session(logical_id, "upload_artifact").await?;

        self.upload_for_session(logical_id, &session, upload, async { Ok(chunks) })
            .await
    }

    async fn replay_candidate(
        &self,
        session: &SwarmSessionRow,
        upload: &ArtifactUpload,
    ) -> Result<Option<ArtifactRow>, SwarmError> {
        let Some(key) = upload.idempotency_key.as_deref() else {
            return Ok(None);
        };
        let row = self
            .artifact_store("get_artifact_by_idempotency")?
            .get_artifact_by_idempotency(&session.logical_id, &session.root_session_id, key)
            .await
            .map_err(|error| store_error("get_artifact_by_idempotency", error))?;
        if row
            .as_ref()
            .is_some_and(|row| !upload.definition_matches(row))
        {
            return Err(SwarmError::artifact_conflict());
        }
        Ok(row)
    }

    // Delay opening the workspace until the store has pinned the exact root.
    // Do not hold a database connection while writing to blob storage.
    pub(crate) async fn upload_for_session<S>(
        &self,
        logical_id: &LogicalId,
        session: &SwarmSessionRow,
        upload: &ArtifactUpload,
        open: impl std::future::Future<Output = Result<S, SwarmError>> + Send,
    ) -> Result<UploadOutcome, SwarmError>
    where
        S: Stream<Item = Result<Bytes, std::io::Error>> + Send,
    {
        let replay = self.replay_candidate(session, upload).await?.is_some();
        let staged = {
            let _permit = self.workspace_reads.acquire().await.map_err(|error| {
                SwarmError::storage_unavailable("workspace_read").with_source(error)
            })?;
            let _guard = self
                .artifact_store("lock_artifact_session")?
                .lock_artifact_session(logical_id.as_str(), &session.root_session_id)
                .await
                .map_err(|error| match error {
                    StoreError::NotFound(_) => SwarmError::unknown_agent(logical_id.as_str()),
                    other => store_error("lock_artifact_session", other),
                })?;
            tokio::time::timeout(self.io_timeout, async {
                self.stage_body(open.await?).await
            })
            .await
            .map_err(|error| {
                SwarmError::storage_unavailable("workspace_read").with_source(error)
            })??
        };
        // Deletion or replacement of an idempotency key can race staging.
        if replay {
            if let Some(row) = self.replay_candidate(session, upload).await? {
                if row.sha256 != staged.sha256 {
                    return Err(SwarmError::artifact_conflict());
                }
                let size = self.blob_size(&row.sha256, "stat_artifact").await?;
                return Ok(UploadOutcome {
                    artifact: project(session, row, size)?,
                    replayed: true,
                });
            }
        }

        let key = cas_key(&staged.sha256).ok_or_else(|| {
            tracing::warn!(
                operation = "upload_artifact",
                "staged hash is not a valid content key"
            );
            SwarmError::storage_unavailable("upload_artifact")
        })?;
        if !self.blob_exists(&key).await? {
            self.timed("write_artifact", self.blobs.write_file(&key, &staged.path))
                .await?;
        }

        let row = ArtifactRow {
            artifact_id: format!("{ARTIFACT_ID_PREFIX}{}", Uuid::new_v4().simple()),
            logical_id: logical_id.as_str().to_owned(),
            name: upload.name.clone(),
            sha256: staged.sha256.clone(),
            metadata: upload.metadata.clone(),
            source: upload.source.clone(),
            created_at: crate::domain::official::unix_now(),
            expires_at: None,
            idempotency_key: upload.idempotency_key.clone(),
        };
        match self
            .artifact_store("create_artifact")?
            .create_artifact(&session.root_session_id, row.clone())
            .await
        {
            Ok(()) => {}
            Err(StoreError::Conflict(reason)) => {
                // A concurrent upload with the same idempotency key may have
                // won the race; replay it when the definition and hash agree.
                if let Some(existing) = self.replay_candidate(session, upload).await? {
                    if existing.sha256 != staged.sha256 {
                        return Err(SwarmError::artifact_conflict());
                    }
                    let size = self.blob_size(&existing.sha256, "stat_artifact").await?;
                    return Ok(UploadOutcome {
                        artifact: project(session, existing, size)?,
                        replayed: true,
                    });
                }
                tracing::warn!(error = %reason, "artifact metadata insert conflicted");
                return Err(SwarmError::artifact_conflict());
            }
            Err(StoreError::NotFound(_)) => {
                return Err(SwarmError::unknown_agent(logical_id.as_str()));
            }
            Err(error) => return Err(store_error("create_artifact", error)),
        }

        let size = self.blob_size(&row.sha256, "stat_artifact").await?;
        let artifact = project(session, row, size)?;
        Ok(UploadOutcome {
            artifact,
            replayed: false,
        })
    }

    /// Stream the upload body into a unique staging file while hashing it. The
    /// returned guard removes the file on drop, including on error paths.
    async fn stage_body(
        &self,
        chunks: impl Stream<Item = Result<Bytes, std::io::Error>> + Send,
    ) -> Result<StagedUpload, SwarmError> {
        let mut directory = tokio::fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        directory.mode(0o700);
        directory.create(&self.staging_dir).await.map_err(|error| {
            tracing::warn!(error = %error, "cannot create artifact staging directory");
            SwarmError::storage_unavailable("stage_artifact").with_source(error)
        })?;
        let path = self
            .staging_dir
            .join(format!("upload-{}.part", Uuid::new_v4().simple()));
        // Cancellation cannot stop an in-flight filesystem operation. Create
        // the cleanup guard in that very task, before handing ownership back.
        let (file, mut staged) = tokio::task::spawn_blocking(move || {
            let mut options = std::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options
                .open(&path)
                .map(|file| (file, StagedUpload::new(path)))
        })
        .await
        .map_err(|error| SwarmError::storage_unavailable("stage_artifact").with_source(error))?
        .map_err(|error| {
            tracing::warn!(error = %error, "cannot create artifact staging file");
            SwarmError::storage_unavailable("stage_artifact").with_source(error)
        })?;
        let mut file = tokio::fs::File::from_std(file);
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut chunks = Box::pin(chunks);
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|error| {
                tracing::warn!(error = %error, "artifact upload body could not be read");
                SwarmError::invalid_input("cannot read artifact body").with_source(error)
            })?;
            if chunk.is_empty() {
                continue;
            }
            let next = size.saturating_add(chunk.len() as u64);
            if next > self.max_file_bytes {
                return Err(SwarmError::artifact_too_large(self.max_file_bytes));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|error| {
                tracing::warn!(error = %error, "cannot write artifact staging file");
                SwarmError::storage_unavailable("stage_artifact").with_source(error)
            })?;
            size = next;
        }
        file.flush().await.map_err(|error| {
            tracing::warn!(error = %error, "cannot flush artifact staging file");
            SwarmError::storage_unavailable("stage_artifact").with_source(error)
        })?;
        drop(file);
        staged.sha256 = hex(&hasher.finalize());
        Ok(staged)
    }
}

struct StagedUpload {
    path: PathBuf,
    sha256: String,
}

impl StagedUpload {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            sha256: String::new(),
        }
    }
}

impl Drop for StagedUpload {
    fn drop(&mut self) {
        // Best-effort cleanup: a leftover staging file is harmless, an upload
        // failure is not hidden by a cleanup error.
        let _ = std::fs::remove_file(&self.path);
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

fn environment_id(session: &SwarmSessionRow) -> String {
    session
        .environment
        .clone()
        .normalized()
        .id
        .unwrap_or_default()
}

fn project(
    session: &SwarmSessionRow,
    row: ArtifactRow,
    size: u64,
) -> Result<OfficialArtifact, SwarmError> {
    let size_bytes = i64::try_from(size).map_err(|_| {
        tracing::warn!("artifact blob size does not fit the official int64 field");
        SwarmError::storage_unavailable("project_artifact")
    })?;
    Ok(OfficialArtifact {
        id: row.artifact_id,
        object: ARTIFACT_OBJECT.to_owned(),
        session_id: session.logical_id.clone(),
        environment_id: environment_id(session),
        turn_id: String::new(),
        path: row.name,
        size_bytes,
        created_at: row.created_at,
    })
}

fn store_error(operation: &'static str, error: StoreError) -> SwarmError {
    tracing::warn!(operation, error = %error, "artifact metadata store operation failed");
    SwarmError::storage_unavailable(operation).with_source(error)
}

fn blob_error(operation: &'static str, error: BlobError) -> SwarmError {
    match error {
        BlobError::RangeNotSatisfied => SwarmError::invalid_range(),
        BlobError::NotFound | BlobError::Unavailable(_) => {
            tracing::warn!(operation, %error, "artifact blob store operation failed");
            SwarmError::storage_unavailable(operation).with_source(error)
        }
    }
}

#[cfg(test)]
#[path = "service_fixture_test.rs"]
mod test_fixture;

#[cfg(test)]
#[path = "service_test.rs"]
mod tests;

#[cfg(test)]
#[path = "service_failure_test.rs"]
mod failure_tests;

#[cfg(test)]
#[path = "service_upload_test.rs"]
mod upload_tests;
