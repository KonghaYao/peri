use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{stream, StreamExt};
use serde_json::Map;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::{ArtifactOptions, ArtifactService, ArtifactUpload, UploadOutcome};
use crate::artifacts::blob::{
    cas_key, ArtifactBlobStore, BlobError, BlobRange, BlobStat, BlobStream,
};
use crate::domain::{
    ArtifactRow, ArtifactsWindow, EnvironmentKind, EnvironmentRef, ErrorCode, ErrorKind, ItemOrder,
    LogicalId, SessionAgentAttributes, SessionState, SwarmError, DEFAULT_ARTIFACT_SOURCE,
};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

#[derive(Default)]
pub(crate) struct FakeBlobs {
    pub(crate) files: Mutex<HashMap<String, Bytes>>,
    pub(crate) stat_calls: AtomicUsize,
    pub(crate) write_calls: AtomicUsize,
    pub(crate) open_calls: AtomicUsize,
    pub(crate) delete_calls: AtomicUsize,
    pub(crate) stat_unavailable: AtomicBool,
    pub(crate) write_unavailable: AtomicBool,
    pub(crate) open_unavailable: AtomicBool,
    pub(crate) stat_delay: Mutex<Option<Duration>>,
    pub(crate) stats_in_flight: AtomicUsize,
    pub(crate) max_stats_in_flight: AtomicUsize,
}

impl FakeBlobs {
    pub(crate) fn put(&self, key: &str, bytes: impl Into<Bytes>) {
        self.files
            .lock()
            .expect("fake blobs")
            .insert(key.to_owned(), bytes.into());
    }

    pub(crate) fn remove(&self, key: &str) {
        self.files.lock().expect("fake blobs").remove(key);
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.files.lock().expect("fake blobs").contains_key(key)
    }

    pub(crate) fn set_stat_delay(&self, delay: Duration) {
        *self.stat_delay.lock().expect("stat delay") = Some(delay);
    }
}

struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl ArtifactBlobStore for FakeBlobs {
    async fn stat(&self, key: &str) -> Result<BlobStat, BlobError> {
        self.stat_calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.stat_delay.lock().expect("stat delay");
        if let Some(delay) = delay {
            let current = self.stats_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_stats_in_flight
                .fetch_max(current, Ordering::SeqCst);
            let _guard = InFlight(&self.stats_in_flight);
            tokio::time::sleep(delay).await;
        }
        if self.stat_unavailable.load(Ordering::SeqCst) {
            return Err(BlobError::Unavailable("stat backend down".to_owned()));
        }
        match self.files.lock().expect("fake blobs").get(key) {
            Some(bytes) => Ok(BlobStat {
                size: bytes.len() as u64,
            }),
            None => Err(BlobError::NotFound),
        }
    }

    async fn write_file(&self, key: &str, path: &Path) -> Result<(), BlobError> {
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        if self.write_unavailable.load(Ordering::SeqCst) {
            return Err(BlobError::Unavailable(
                "/secret/bucket/path is down".to_owned(),
            ));
        }
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|error| BlobError::Unavailable(format!("read staging: {error}")))?;
        self.put(key, Bytes::from(bytes));
        Ok(())
    }

    async fn open(&self, key: &str, range: Option<BlobRange>) -> Result<BlobStream, BlobError> {
        self.open_calls.fetch_add(1, Ordering::SeqCst);
        if self.open_unavailable.load(Ordering::SeqCst) {
            return Err(BlobError::Unavailable("open backend down".to_owned()));
        }
        let bytes = self
            .files
            .lock()
            .expect("fake blobs")
            .get(key)
            .cloned()
            .ok_or(BlobError::NotFound)?;
        let slice = match range {
            None => bytes,
            Some(range) => {
                let start =
                    usize::try_from(range.offset).map_err(|_| BlobError::RangeNotSatisfied)?;
                if start > bytes.len() {
                    return Err(BlobError::RangeNotSatisfied);
                }
                let end = start
                    .saturating_add(usize::try_from(range.length).unwrap_or(usize::MAX))
                    .min(bytes.len());
                bytes.slice(start..end)
            }
        };
        let chunk: Result<Bytes, BlobError> = Ok(slice);
        Ok(Box::pin(stream::iter(vec![chunk])))
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.delete_calls.fetch_add(1, Ordering::SeqCst);
        self.remove(key);
        Ok(())
    }
}

pub(crate) struct Fixture {
    pub(crate) staging: TempDir,
    pub(crate) store: Arc<MemorySwarmStore>,
    pub(crate) blobs: Arc<FakeBlobs>,
    pub(crate) service: ArtifactService,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::with(8, 2_000, 1024 * 1024)
    }

    pub(crate) fn with(read_concurrency: u32, io_timeout_ms: u64, max_file_bytes: u64) -> Self {
        let staging = TempDir::new().expect("staging dir");
        let store = Arc::new(MemorySwarmStore::new());
        let blobs = Arc::new(FakeBlobs::default());
        let service = ArtifactService::new(
            Arc::clone(&store) as Arc<dyn SwarmStore>,
            Arc::clone(&blobs) as Arc<dyn ArtifactBlobStore>,
            ArtifactOptions {
                staging_dir: staging.path().to_path_buf(),
                max_file_bytes,
                read_concurrency,
                io_timeout: Duration::from_millis(io_timeout_ms),
            },
        );
        Self {
            staging,
            store,
            blobs,
            service,
        }
    }

    pub(crate) fn staged_files(&self) -> usize {
        std::fs::read_dir(self.staging.path())
            .map(|entries| entries.count())
            .unwrap_or(0)
    }

    pub(crate) async fn session(&self, logical_id: &str, environment: EnvironmentRef) {
        self.store
            .swarm_upsert_session(session_row(logical_id, environment))
            .await
            .expect("seed session");
    }

    pub(crate) async fn artifact(&self, row: ArtifactRow) {
        self.store
            .swarm_artifacts()
            .expect("artifacts port")
            .create_artifact(&format!("root-{}", row.logical_id), row)
            .await
            .expect("seed artifact");
    }

    pub(crate) async fn stored(&self, logical_id: &str, artifact_id: &str) -> Option<ArtifactRow> {
        self.store
            .swarm_artifacts()
            .expect("artifacts port")
            .get_artifact(logical_id, artifact_id)
            .await
            .expect("get artifact")
    }
}

pub(crate) fn session_row(logical_id: &str, environment: EnvironmentRef) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: format!("root-{logical_id}"),
        actor_key: format!("agent/{logical_id}"),
        cwd: "/workspace".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: SessionAgentAttributes::default(),
        environment,
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

pub(crate) fn hosted(environment_id: &str) -> EnvironmentRef {
    EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(environment_id.to_owned()),
    }
}

pub(crate) fn logical(id: &str) -> LogicalId {
    LogicalId::parse(id).expect("logical id")
}

pub(crate) fn sha_hex(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn row(
    logical_id: &str,
    artifact_id: &str,
    name: &str,
    sha256: &str,
    created_at: i64,
) -> ArtifactRow {
    ArtifactRow {
        artifact_id: artifact_id.to_owned(),
        logical_id: logical_id.to_owned(),
        name: name.to_owned(),
        sha256: sha256.to_owned(),
        metadata: Map::new(),
        source: DEFAULT_ARTIFACT_SOURCE.to_owned(),
        created_at,
        expires_at: None,
        idempotency_key: None,
    }
}

pub(crate) fn seed_blob(fixture: &Fixture, content: &[u8]) -> String {
    let sha = sha_hex(content);
    let key = cas_key(&sha).expect("cas key");
    fixture.blobs.put(&key, Bytes::copy_from_slice(content));
    sha
}

pub(crate) fn upload_chunks(
    body: &'static [u8],
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    stream::iter(vec![Ok(Bytes::from_static(body))])
}

pub(crate) fn upload(name: &str) -> ArtifactUpload {
    ArtifactUpload::new(name.to_owned(), None, Map::new(), None)
}

pub(crate) async fn run_upload(
    service: &ArtifactService,
    logical_id: &str,
    upload: &ArtifactUpload,
    body: &'static [u8],
) -> Result<UploadOutcome, SwarmError> {
    service
        .upload(&logical(logical_id), upload, upload_chunks(body))
        .await
}

pub(crate) async fn collect(stream: BlobStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut stream = stream;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.expect("chunk"));
    }
    bytes
}

pub(crate) fn window(
    order: ItemOrder,
    after: Option<&str>,
    limit: u32,
    environment: Option<&str>,
) -> ArtifactsWindow {
    ArtifactsWindow {
        order,
        after: after.map(str::to_owned),
        limit,
        environment_id: environment.map(str::to_owned),
    }
}

pub(crate) fn assert_storage_unavailable(error: &SwarmError) {
    assert_eq!(error.kind(), ErrorKind::Unavailable, "{error:?}");
    assert_eq!(error.code(), ErrorCode::StorageUnavailable, "{error:?}");
    assert_eq!(error.message(), "artifact storage is unavailable");
    assert!(error.details().is_null(), "{error:?}");
    let rendered = format!("{error} {}", error.details());
    for leaked in ["/secret", "bucket", "backend down", "staging"] {
        assert!(!rendered.contains(leaked), "leaked `{leaked}`: {rendered}");
    }
}

pub(crate) fn assert_error(error: &SwarmError, kind: ErrorKind, code: ErrorCode) {
    assert_eq!(error.kind(), kind, "{error:?}");
    assert_eq!(error.code(), code, "{error:?}");
}
