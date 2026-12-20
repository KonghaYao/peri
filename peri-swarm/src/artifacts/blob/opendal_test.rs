use std::time::Duration;

use futures::StreamExt;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::OpenDalBlobs;
use crate::artifacts::blob::{
    cas_key, ArtifactBlobStore, BlobError, BlobRange, BlobStat, BlobStream,
};
use crate::config::{ArtifactsBackend, ArtifactsConfig, FsArtifactsConfig};

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

fn cas_key_for(content: &[u8]) -> String {
    let digest = hex(&Sha256::digest(content));
    cas_key(&digest).expect("valid sha256 digest")
}

fn fs_config(root: &std::path::Path) -> ArtifactsConfig {
    ArtifactsConfig {
        backend: ArtifactsBackend::Fs(FsArtifactsConfig {
            root: root.to_path_buf(),
        }),
        staging_dir: root.join(".staging"),
        max_file_bytes: 1024 * 1024,
        read_concurrency: 4,
        io_timeout: Duration::from_secs(5),
    }
}

async fn collect(mut stream: BlobStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.expect("blob chunk"));
    }
    bytes
}

#[tokio::test]
async fn fs_backend_round_trips_write_stat_open_range_and_delete() {
    let store_root = TempDir::new().expect("blob root");
    let staging = TempDir::new().expect("staging");
    let blobs = OpenDalBlobs::from_config(&fs_config(store_root.path())).expect("fs operator");
    let content = b"hello artifact";
    let key = cas_key_for(content);

    assert!(matches!(
        blobs.stat(&key).await.expect_err("missing before write"),
        BlobError::NotFound
    ));

    let staging_file = staging.path().join("upload.part");
    std::fs::write(&staging_file, content).expect("staging file");
    blobs
        .write_file(&key, &staging_file)
        .await
        .expect("write blob");
    assert_eq!(
        blobs.stat(&key).await.expect("stat"),
        BlobStat {
            size: content.len() as u64
        }
    );

    assert_eq!(
        collect(blobs.open(&key, None).await.expect("open")).await,
        content
    );
    assert_eq!(
        collect(
            blobs
                .open(
                    &key,
                    Some(BlobRange {
                        offset: 2,
                        length: 4
                    })
                )
                .await
                .expect("range")
        )
        .await,
        b"llo "
    );
    assert!(collect(
        blobs
            .open(
                &key,
                Some(BlobRange {
                    offset: 0,
                    length: 0
                })
            )
            .await
            .expect("empty range")
    )
    .await
    .is_empty());

    blobs.delete(&key).await.expect("delete");
    assert!(matches!(
        blobs.stat(&key).await.expect_err("deleted"),
        BlobError::NotFound
    ));
    blobs
        .delete(&key)
        .await
        .expect("missing delete is not an error");
}

#[tokio::test]
async fn invalid_cas_keys_are_rejected_by_every_operation() {
    let store_root = TempDir::new().expect("blob root");
    let staging = TempDir::new().expect("staging");
    let blobs = OpenDalBlobs::from_config(&fs_config(store_root.path())).expect("fs operator");
    let file = staging.path().join("part");
    std::fs::write(&file, b"data").expect("part");

    for key in ["", "bad", "aa/bb/short", "../aa/bb/rest"] {
        for error in [
            blobs.stat(key).await.expect_err("stat"),
            blobs.write_file(key, &file).await.expect_err("write"),
            blobs.open(key, None).await.err().expect("open"),
            blobs.delete(key).await.expect_err("delete"),
        ] {
            assert!(
                matches!(error, BlobError::Unavailable(ref message) if message.contains("invalid artifact blob key")),
                "{key}: {error}"
            );
        }
    }
}

#[tokio::test]
async fn write_file_reports_a_missing_staging_file_as_unavailable() {
    let store_root = TempDir::new().expect("blob root");
    let blobs = OpenDalBlobs::from_config(&fs_config(store_root.path())).expect("fs operator");
    let key = cas_key_for(b"missing staging");
    let error = blobs
        .write_file(&key, &store_root.path().join("does-not-exist.part"))
        .await
        .expect_err("missing staging");
    assert!(matches!(error, BlobError::Unavailable(_)), "{error}");
}

#[cfg(not(feature = "artifacts-s3"))]
#[test]
fn s3_backend_is_unavailable_without_the_feature() {
    let config = ArtifactsConfig {
        backend: ArtifactsBackend::S3(crate::config::S3ArtifactsConfig {
            bucket: "bucket".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint: None,
            prefix: None,
            force_path_style: true,
            access_key_id: zeroize::Zeroizing::new("access".to_owned()),
            secret_access_key: zeroize::Zeroizing::new("secret".to_owned()),
            session_token: None,
        }),
        staging_dir: std::path::PathBuf::from("/var/tmp/peri-staging"),
        max_file_bytes: 1024,
        read_concurrency: 1,
        io_timeout: Duration::from_secs(1),
    };
    let error = OpenDalBlobs::from_config(&config).expect_err("s3 feature off");
    assert!(error.to_string().contains("artifacts-s3"), "{error}");
}

#[cfg(feature = "artifacts-s3")]
#[test]
fn s3_backend_builds_an_operator_without_network_or_leaking_credentials() {
    let config = ArtifactsConfig {
        backend: ArtifactsBackend::S3(crate::config::S3ArtifactsConfig {
            bucket: "bucket".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint: Some("http://127.0.0.1:1".to_owned()),
            prefix: Some("artifacts".to_owned()),
            force_path_style: true,
            access_key_id: zeroize::Zeroizing::new("access-value".to_owned()),
            secret_access_key: zeroize::Zeroizing::new("secret-value".to_owned()),
            session_token: None,
        }),
        staging_dir: std::path::PathBuf::from("/var/tmp/peri-staging"),
        max_file_bytes: 1024,
        read_concurrency: 1,
        io_timeout: Duration::from_secs(1),
    };
    let blobs = OpenDalBlobs::from_config(&config).expect("s3 operator builds offline");
    let rendered = format!("{blobs:?}");
    assert!(!rendered.contains("access-value"));
    assert!(!rendered.contains("secret-value"));
    assert!(!rendered.contains("bucket"));
}

#[cfg(unix)]
#[test]
fn fs_root_must_be_valid_utf8() {
    use std::os::unix::ffi::OsStringExt;

    let invalid = std::ffi::OsString::from_vec(vec![b'/', b't', b'm', b'p', b'/', 0xff]);
    let config = ArtifactsConfig {
        backend: ArtifactsBackend::Fs(FsArtifactsConfig {
            root: std::path::PathBuf::from(invalid),
        }),
        staging_dir: std::path::PathBuf::from("/var/tmp/peri-staging"),
        max_file_bytes: 1024,
        read_concurrency: 1,
        io_timeout: Duration::from_secs(1),
    };
    let error = OpenDalBlobs::from_config(&config).expect_err("non utf-8 root");
    assert!(error.to_string().contains("not valid UTF-8"), "{error}");
}

#[tokio::test]
async fn aborted_writes_never_publish_partial_cas_objects() {
    let root = TempDir::new().unwrap();
    let blobs = OpenDalBlobs::from_config(&fs_config(root.path())).unwrap();
    let key = cas_key_for(b"complete");
    let mut writer = blobs.operator.writer(&key).await.unwrap();
    writer.write("partial").await.unwrap();
    assert!(matches!(blobs.stat(&key).await, Err(BlobError::NotFound)));
    writer.abort().await.unwrap();
    assert!(matches!(blobs.stat(&key).await, Err(BlobError::NotFound)));
    let path = root.path().join("retry");
    std::fs::write(&path, b"complete").unwrap();
    blobs.write_file(&key, &path).await.unwrap();
    assert_eq!(
        collect(blobs.open(&key, None).await.unwrap()).await,
        b"complete"
    );
}

#[tokio::test]
async fn dropping_an_unfinished_upload_cleans_the_atomic_file() {
    let root = TempDir::new().unwrap();
    let blobs = OpenDalBlobs::from_config(&fs_config(root.path())).unwrap();
    let key = cas_key_for(b"complete");
    let mut writer = blobs.operator.writer(&key).await.unwrap();
    writer.write("partial").await.unwrap();
    let has_temp = || {
        std::fs::read_dir(root.path().join(".atomic"))
            .unwrap()
            .next()
            .is_some()
    };
    assert!(has_temp());
    drop(super::PendingWrite {
        writer: Some(writer),
        timeout: blobs.io_timeout,
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while has_temp() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("abort removes the unpublished file");
    assert!(matches!(blobs.stat(&key).await, Err(BlobError::NotFound)));
}
