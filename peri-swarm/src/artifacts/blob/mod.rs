//! Blob storage port for artifact bytes.
//!
//! Artifacts are content-addressed by SHA-256: the key is
//! `aa/bb/<remaining 60 hex>`. Only [`opendal`] imports the OpenDAL crate; the
//! service layer depends on [`ArtifactBlobStore`] so tests can substitute a
//! fake without touching the filesystem.

mod opendal;

pub use opendal::OpenDalBlobs;

use std::path::Path;
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures::Stream;

/// Construction failure of a blob backend (invalid root, unsupported build).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BlobInitError(pub String);

/// Failure classes of the blob port. Internal details are logged by the
/// service and never returned to a caller.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    #[error("artifact blob not found")]
    NotFound,
    #[error("requested byte range is not satisfiable")]
    RangeNotSatisfied,
    #[error("artifact blob store failed: {0}")]
    Unavailable(String),
}

/// Live blob metadata. Size is read from the blob store, never persisted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlobStat {
    pub size: u64,
}

/// A resolved byte window `[offset, offset + length)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlobRange {
    pub offset: u64,
    pub length: u64,
}

/// Parse one HTTP `Range` header value against a known blob size.
///
/// Only a single byte interval is supported: `bytes=a-b`, `bytes=a-` and the
/// suffix form `bytes=-n`. Another unit, multiple intervals, a malformed value
/// or a window outside the blob all map to [`BlobError::RangeNotSatisfied`] so
/// the HTTP layer answers `416 invalid_range`.
pub fn parse_range(value: &str, size: u64) -> Result<BlobRange, BlobError> {
    let value = value.trim();
    let (unit, spec) = value.split_once('=').ok_or(BlobError::RangeNotSatisfied)?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return Err(BlobError::RangeNotSatisfied);
    }
    let spec = spec.trim();
    if spec.contains(',') {
        return Err(BlobError::RangeNotSatisfied);
    }
    let (start_text, end_text) = spec.split_once('-').ok_or(BlobError::RangeNotSatisfied)?;
    let start_text = start_text.trim();
    let end_text = end_text.trim();
    if start_text.is_empty() {
        let suffix = parse_range_number(end_text)?;
        if suffix == 0 || size == 0 {
            return Err(BlobError::RangeNotSatisfied);
        }
        let length = suffix.min(size);
        return Ok(BlobRange {
            offset: size - length,
            length,
        });
    }
    let start = parse_range_number(start_text)?;
    if start >= size {
        return Err(BlobError::RangeNotSatisfied);
    }
    let end = if end_text.is_empty() {
        size - 1
    } else {
        parse_range_number(end_text)?
    };
    if end < start {
        return Err(BlobError::RangeNotSatisfied);
    }
    let end = end.min(size - 1);
    Ok(BlobRange {
        offset: start,
        length: end - start + 1,
    })
}

fn parse_range_number(text: &str) -> Result<u64, BlobError> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(BlobError::RangeNotSatisfied);
    }
    text.parse::<u64>()
        .map_err(|_| BlobError::RangeNotSatisfied)
}

/// Streaming blob body. A stream error aborts the HTTP response; it is never
/// converted into a clean end-of-body.
pub type BlobStream = Pin<Box<dyn Stream<Item = Result<Bytes, BlobError>> + Send>>;

/// An empty body for a zero-length range without issuing a storage read.
pub fn empty_blob_stream() -> BlobStream {
    Box::pin(futures::stream::empty())
}

/// Content-addressed key for a lowercase SHA-256 hex digest:
/// `aa/bb/<remaining 60>`. Returns `None` for any other shape so a corrupted
/// row can never escape the CAS namespace.
#[must_use]
pub fn cas_key(sha256: &str) -> Option<String> {
    if !is_sha256_hex(sha256) {
        return None;
    }
    Some(format!(
        "{}/{}/{}",
        &sha256[0..2],
        &sha256[2..4],
        &sha256[4..]
    ))
}

pub(crate) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn valid_cas_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let (Some(first), Some(second), Some(rest), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    first.len() == 2
        && second.len() == 2
        && rest.len() == 60
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'/'))
}

#[async_trait]
pub trait ArtifactBlobStore: Send + Sync {
    /// Live blob size. Missing blobs are [`BlobError::NotFound`]; this port
    /// never fabricates a size.
    async fn stat(&self, key: &str) -> Result<BlobStat, BlobError>;
    /// Copy a complete local staging file to `key`. The caller already knows the
    /// content hash; a concurrent identical write is harmless.
    async fn write_file(&self, key: &str, path: &Path) -> Result<(), BlobError>;
    /// Stream the blob, or one byte window of it. `None` reads the whole blob.
    async fn open(&self, key: &str, range: Option<BlobRange>) -> Result<BlobStream, BlobError>;
    /// Delete one blob. A missing blob is not an error.
    async fn delete(&self, key: &str) -> Result<(), BlobError>;
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod tests;
