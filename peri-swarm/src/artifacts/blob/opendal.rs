//! OpenDAL adapter for the artifact blob port.
//!
//! This is the only module that names the `opendal` crate
//! (`scripts/check_architecture.py`). The filesystem backend is always
//! compiled; S3 and its HTTP transport require the `artifacts-s3` feature.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use opendal::{BytesRange, ErrorKind, Operator};

use super::{ArtifactBlobStore, BlobError, BlobInitError, BlobRange, BlobStat, BlobStream};
use crate::config::{ArtifactsBackend, ArtifactsConfig, FsArtifactsConfig};

/// Read/write chunk size for one blob operation. Large enough to avoid a
/// syscall per tiny chunk, small enough to keep memory bounded for 100 MiB
/// uploads.
const CHUNK_BYTES: usize = 256 * 1024;

pub struct OpenDalBlobs {
    operator: Operator,
    io_timeout: Duration,
}

impl std::fmt::Debug for OpenDalBlobs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenDalBlobs")
            .field("io_timeout", &self.io_timeout)
            .finish_non_exhaustive()
    }
}

impl OpenDalBlobs {
    /// Build an operator from validated deployment settings. No network call
    /// happens here; an invalid root or builder configuration fails startup.
    pub fn from_config(config: &ArtifactsConfig) -> Result<Self, BlobInitError> {
        let operator = match &config.backend {
            ArtifactsBackend::Fs(fs) => build_fs(fs)?,
            ArtifactsBackend::S3(s3) => build_s3(s3)?,
        };
        Ok(Self {
            operator,
            io_timeout: config.io_timeout,
        })
    }
}

fn build_fs(config: &FsArtifactsConfig) -> Result<Operator, BlobInitError> {
    let root = config
        .root
        .to_str()
        .ok_or_else(|| BlobInitError("artifact root is not valid UTF-8".to_owned()))?;
    // Keep the temporary object on the destination filesystem. Only close()
    // may publish the CAS key, so a cancelled writer cannot poison retries.
    let atomic = config.root.join(".atomic");
    let atomic = atomic
        .to_str()
        .ok_or_else(|| BlobInitError("invalid atomic write path".to_owned()))?;
    let builder = opendal::services::Fs::default()
        .root(root)
        .atomic_write_dir(atomic);
    Operator::new(builder)
        .map_err(|error| BlobInitError(format!("fs backend: {}", error.message())))
}

#[cfg(feature = "artifacts-s3")]
fn build_s3(config: &crate::config::S3ArtifactsConfig) -> Result<Operator, BlobInitError> {
    use opendal::services::S3;

    let mut builder = S3::default()
        .bucket(&config.bucket)
        .region(&config.region)
        .access_key_id(config.access_key_id.as_str())
        .secret_access_key(config.secret_access_key.as_str())
        .disable_config_load();
    if let Some(endpoint) = config.endpoint.as_deref() {
        builder = builder.endpoint(endpoint);
    }
    if let Some(prefix) = config.prefix.as_deref() {
        builder = builder.root(prefix);
    }
    if let Some(token) = config.session_token.as_deref() {
        builder = builder.session_token(token);
    }
    if !config.force_path_style {
        builder = builder.enable_virtual_host_style();
    }
    let operator = Operator::new(builder)
        .map_err(|error| BlobInitError(format!("s3 backend: {}", error.message())))?;
    // Per-operator transport: no process-wide OpenDAL default is installed.
    let transport = opendal_http_transport_reqwest::ReqwestTransport::default();
    let context = opendal::OperationContext::new()
        .with_http_transport(opendal::HttpTransporter::new(transport));
    Ok(operator.with_context(context))
}

#[cfg(not(feature = "artifacts-s3"))]
fn build_s3(_config: &crate::config::S3ArtifactsConfig) -> Result<Operator, BlobInitError> {
    Err(BlobInitError(
        "the s3 backend requires the `artifacts-s3` feature".to_owned(),
    ))
}

fn classify(error: opendal::Error) -> BlobError {
    match error.kind() {
        ErrorKind::NotFound => BlobError::NotFound,
        ErrorKind::RangeNotSatisfied => BlobError::RangeNotSatisfied,
        kind => BlobError::Unavailable(format!("{kind:?}: {}", error.message())),
    }
}

fn invalid_key() -> BlobError {
    // Internal invariant: the service only mints keys from `cas_key`.
    BlobError::Unavailable("invalid artifact blob key".to_owned())
}

async fn timed<T>(
    timeout: Duration,
    operation: &'static str,
    future: impl std::future::Future<Output = opendal::Result<T>>,
) -> Result<T, BlobError> {
    match tokio::time::timeout(timeout, future).await {
        Ok(result) => result.map_err(classify),
        Err(_) => Err(BlobError::Unavailable(format!(
            "{operation} timed out after {} ms",
            timeout.as_millis()
        ))),
    }
}

fn timed_stream(stream: opendal::FuturesBytesStream, io_timeout: Duration) -> BlobStream {
    // Per-chunk timeout: a stalled body must not hold a response open forever.
    let state = (Box::pin(stream), false);
    Box::pin(futures::stream::unfold(
        state,
        move |(mut stream, finished)| async move {
            if finished {
                return None;
            }
            match tokio::time::timeout(io_timeout, stream.next()).await {
                Ok(Some(Ok(bytes))) => Some((Ok(bytes), (stream, false))),
                Ok(Some(Err(error))) => Some((
                    Err(BlobError::Unavailable(format!("read stream: {error}"))),
                    (stream, true),
                )),
                Ok(None) => None,
                Err(_) => Some((
                    Err(BlobError::Unavailable(format!(
                        "read stream timed out after {} ms",
                        io_timeout.as_millis()
                    ))),
                    (stream, true),
                )),
            }
        },
    ))
}

// OpenDAL needs an explicit abort to remove an unpublished file or cancel
// multipart uploads. Dropping the request can interrupt any await below.
struct PendingWrite {
    writer: Option<opendal::Writer>,
    timeout: Duration,
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        let Some(mut writer) = self.writer.take() else {
            return;
        };
        let timeout = self.timeout;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(error) = timed(timeout, "abort", writer.abort()).await {
                    tracing::warn!(?error, "could not abort unfinished artifact write");
                }
            });
        }
    }
}

#[async_trait]
impl ArtifactBlobStore for OpenDalBlobs {
    async fn stat(&self, key: &str) -> Result<BlobStat, BlobError> {
        if !super::valid_cas_key(key) {
            return Err(invalid_key());
        }
        let metadata = timed(self.io_timeout, "stat", self.operator.stat(key)).await?;
        if !metadata.is_file() {
            return Err(BlobError::Unavailable(
                "artifact blob is not a regular file".to_owned(),
            ));
        }
        Ok(BlobStat {
            size: metadata.content_length(),
        })
    }

    async fn write_file(&self, key: &str, path: &Path) -> Result<(), BlobError> {
        if !super::valid_cas_key(key) {
            return Err(invalid_key());
        }
        use tokio::io::AsyncReadExt;

        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|error| BlobError::Unavailable(format!("open staging file: {error}")))?;
        let writer = timed(self.io_timeout, "writer_with", self.operator.writer(key)).await?;
        let mut pending = PendingWrite {
            writer: Some(writer),
            timeout: self.io_timeout,
        };
        let writer = pending.writer.as_mut().expect("writer pending until close");
        let mut buffer = vec![0_u8; CHUNK_BYTES];
        loop {
            let read = tokio::time::timeout(self.io_timeout, file.read(&mut buffer))
                .await
                .map_err(|_| BlobError::Unavailable("read staging file timed out".to_owned()))?
                .map_err(|error| BlobError::Unavailable(format!("read staging file: {error}")))?;
            if read == 0 {
                break;
            }
            let chunk = Bytes::copy_from_slice(&buffer[..read]);
            timed(self.io_timeout, "write", writer.write(chunk)).await?;
        }
        timed(self.io_timeout, "close", writer.close()).await?;
        pending.writer = None;
        Ok(())
    }

    async fn open(&self, key: &str, range: Option<BlobRange>) -> Result<BlobStream, BlobError> {
        if !super::valid_cas_key(key) {
            return Err(invalid_key());
        }
        if range.is_some_and(|range| range.length == 0) {
            return Ok(super::empty_blob_stream());
        }
        let reader = timed(self.io_timeout, "reader_with", self.operator.reader(key)).await?;
        let bytes_range = match range {
            Some(range) => BytesRange::new(range.offset, Some(range.length)),
            None => BytesRange::default(),
        };
        let stream = timed(
            self.io_timeout,
            "into_bytes_stream",
            reader.into_bytes_stream(bytes_range),
        )
        .await?;
        Ok(timed_stream(stream, self.io_timeout))
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        if !super::valid_cas_key(key) {
            return Err(invalid_key());
        }
        match tokio::time::timeout(self.io_timeout, self.operator.delete(key)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) if error.kind() == ErrorKind::NotFound => Ok(()),
            Ok(Err(error)) => Err(classify(error)),
            Err(_) => Err(BlobError::Unavailable("blob delete timed out".to_owned())),
        }
    }
}

#[cfg(test)]
#[path = "opendal_test.rs"]
mod tests;
