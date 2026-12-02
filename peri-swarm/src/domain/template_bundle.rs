//! 模板正文的唯一容器编码，以及 workspace seed 的独立摘要。

use std::collections::HashSet;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::environment::MAX_ENVIRONMENT_FILE_BYTES;
use super::workspace::{official_workspace_path, MAX_OFFICIAL_PATH_BYTES};

pub const MAX_FILES: usize = 50;
pub const MAX_FILE_BYTES: usize = MAX_ENVIRONMENT_FILE_BYTES;
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_PATH_BYTES: usize = MAX_OFFICIAL_PATH_BYTES;
pub const MAX_BUNDLE_BYTES: usize = MAX_TOTAL_BYTES + MAX_FILES * (MAX_PATH_BYTES + 8) + 26;
/// 空文件集的 seed transcript 摘要；空集不写对象，但 DB 仍需这个固定值。
pub const EMPTY_SEED_SHA256: &str =
    "808dd94a42f8aec187f2a1f12d3587cf355834afde1f2cdb80c6b5a98d04d04c";
pub(crate) const MAX_OBJECT_KEY_BYTES: usize = 512;
const MAGIC: &[u8; 18] = b"PERI-SWARM-BUNDLE\0";
const VERSION_AND_FLAGS: [u8; 4] = [0, 1, 0, 0];
const SEED_DOMAIN: &[u8] = b"peri.swarm.template-seed/v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TemplateBundleError {
    #[error("too many template files")]
    TooManyFiles,
    #[error("template file is too large")]
    FileTooLarge,
    #[error("template file batch is too large")]
    BatchTooLarge,
    #[error("template bundle is too large")]
    BundleTooLarge,
    #[error("invalid template workspace path")]
    InvalidPath,
    #[error("duplicate template workspace path")]
    DuplicatePath,
    #[error("template workspace file conflicts with a parent directory")]
    ParentPathConflict,
    #[error("template workspace paths are not sorted")]
    UnsortedPaths,
    #[error("invalid template bundle encoding")]
    InvalidEncoding,
    #[error("template file data must be canonical standard base64")]
    InvalidBase64,
    #[error("invalid template file digest")]
    InvalidDigest,
}

/// 正文只交给对象存储或 seed transport；不实现 `Debug` 或 `Serialize`。
pub struct InlineSeedFile {
    path: String,
    data: Vec<u8>,
}

impl InlineSeedFile {
    pub fn new(path: String, data: Vec<u8>) -> Result<Self, TemplateBundleError> {
        validate_seed_path(&path)?;
        if data.len() > MAX_FILE_BYTES {
            return Err(TemplateBundleError::FileTooLarge);
        }
        Ok(Self { path, data })
    }

    pub fn from_base64(path: String, data: &str) -> Result<Self, TemplateBundleError> {
        if data.len() > MAX_FILE_BYTES.div_ceil(3) * 4 {
            return Err(TemplateBundleError::FileTooLarge);
        }
        let decoded = STANDARD
            .decode(data)
            .map_err(|_| TemplateBundleError::InvalidBase64)?;
        if STANDARD.encode(&decoded) != data {
            return Err(TemplateBundleError::InvalidBase64);
        }
        Self::new(path, decoded)
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

/// 可落库的安全清单项，不含正文。读取清单后通过 [`validate_manifest`] 校验。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateManifestEntry {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

pub fn validate_manifest(entries: &[TemplateManifestEntry]) -> Result<(), TemplateBundleError> {
    validate_layout(
        entries.len(),
        entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.size_bytes)),
    )?;
    if entries.iter().any(|entry| !is_sha256(&entry.sha256)) {
        return Err(TemplateBundleError::InvalidDigest);
    }
    Ok(())
}

/// 已校验且按 ASCII 路径排序的文件集。
pub struct TemplateBundle {
    files: Vec<InlineSeedFile>,
    total_bytes: u64,
}

impl TemplateBundle {
    pub fn new(mut files: Vec<InlineSeedFile>) -> Result<Self, TemplateBundleError> {
        check_count(files.len())?;
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Self::from_sorted_files(files)
    }

    fn from_sorted_files(files: Vec<InlineSeedFile>) -> Result<Self, TemplateBundleError> {
        let total_bytes = validate_layout(
            files.len(),
            files
                .iter()
                .map(|file| (file.path.as_str(), file.data.len() as u64)),
        )?;
        Ok(Self { files, total_bytes })
    }

    #[must_use]
    pub fn files(&self) -> &[InlineSeedFile] {
        &self.files
    }

    #[must_use]
    pub fn manifest(&self) -> Vec<TemplateManifestEntry> {
        self.files
            .iter()
            .map(|file| TemplateManifestEntry {
                path: file.path.clone(),
                size_bytes: file.data.len() as u64,
                sha256: sha256_hex(&file.data),
            })
            .collect()
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let path_and_record_bytes: usize = self.files.iter().map(|file| file.path.len() + 8).sum();
        let mut bytes = Vec::with_capacity(26 + path_and_record_bytes + self.total_bytes as usize);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION_AND_FLAGS);
        bytes.extend_from_slice(&(self.files.len() as u32).to_be_bytes());
        for file in &self.files {
            bytes.extend_from_slice(&(file.path.len() as u32).to_be_bytes());
            bytes.extend_from_slice(file.path.as_bytes());
            bytes.extend_from_slice(&(file.data.len() as u32).to_be_bytes());
            bytes.extend_from_slice(&file.data);
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, TemplateBundleError> {
        use TemplateBundleError::{BundleTooLarge, InvalidEncoding, InvalidPath};

        if bytes.len() > MAX_BUNDLE_BYTES {
            return Err(BundleTooLarge);
        }
        let mut input = bytes
            .strip_prefix(MAGIC.as_slice())
            .ok_or(InvalidEncoding)?;
        input = input
            .strip_prefix(&VERSION_AND_FLAGS)
            .ok_or(InvalidEncoding)?;
        let count = take_u32(&mut input)?;
        check_count(count)?;

        let mut total = 0;
        let mut files = Vec::with_capacity(count);
        for _ in 0..count {
            let path_len = take_u32(&mut input)?;
            if path_len > MAX_PATH_BYTES {
                return Err(InvalidPath);
            }
            let path =
                std::str::from_utf8(take_bytes(&mut input, path_len)?).map_err(|_| InvalidPath)?;
            let data_len = take_u32(&mut input)?;
            add_size(&mut total, data_len as u64)?;
            let data = take_bytes(&mut input, data_len)?;
            files.push(InlineSeedFile {
                path: path.to_owned(),
                data: data.to_vec(),
            });
        }
        if !input.is_empty() {
            return Err(InvalidEncoding);
        }
        Self::from_sorted_files(files)
    }

    #[must_use]
    pub fn seed_sha256(&self) -> String {
        let mut state = Sha256::new();
        state.update(SEED_DOMAIN);
        state.update((self.files.len() as u32).to_be_bytes());
        state.update(self.total_bytes.to_be_bytes());
        for file in &self.files {
            state.update((file.path.len() as u32).to_be_bytes());
            state.update(file.path.as_bytes());
            state.update((file.data.len() as u64).to_be_bytes());
            state.update(&file.data);
        }
        digest_hex(&state.finalize())
    }
}

/// 对原始容器字节求 SHA-256，不重新编码；读取方可在解码前核对对象摘要。
#[must_use]
pub fn bundle_sha256(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

pub(crate) fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// `swarm_templates_blob_key_shape` 的同一形状，供内存 store 与对象层复用。
pub(crate) fn is_template_object_key(key: &str, digest: &str) -> bool {
    key.len() <= MAX_OBJECT_KEY_BYTES
        && key.len() > digest.len() + "/.bundle".len()
        && key
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-' | b'/')
        })
        && !key.contains("..")
        && !key.contains("//")
        && !key.ends_with('/')
        && key.ends_with(&format!("/{digest}.bundle"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    digest_hex(&Sha256::digest(bytes))
}

fn digest_hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn validate_seed_path(path: &str) -> Result<(), TemplateBundleError> {
    use TemplateBundleError::InvalidPath;

    official_workspace_path(path, false).map_err(|_| InvalidPath)?;
    let mut segments = path["/workspace/".len()..].split('/');
    if segments
        .clone()
        .next()
        .is_some_and(|part| part.eq_ignore_ascii_case("outputs"))
    {
        return Err(InvalidPath);
    }
    for part in segments.clone() {
        let mut bytes = part.bytes();
        if part.len() > 255
            || part.ends_with('.')
            || !bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(InvalidPath);
        }
    }
    if segments.next_back().is_some_and(|part| {
        part.eq_ignore_ascii_case("claude.md") || part.eq_ignore_ascii_case("agents.md")
    }) {
        return Err(InvalidPath);
    }
    Ok(())
}

fn check_count(count: usize) -> Result<(), TemplateBundleError> {
    if count > MAX_FILES {
        return Err(TemplateBundleError::TooManyFiles);
    }
    Ok(())
}

fn add_size(total: &mut u64, size: u64) -> Result<(), TemplateBundleError> {
    if size > MAX_FILE_BYTES as u64 {
        return Err(TemplateBundleError::FileTooLarge);
    }
    *total += size;
    if *total > MAX_TOTAL_BYTES as u64 {
        return Err(TemplateBundleError::BatchTooLarge);
    }
    Ok(())
}

fn validate_layout<'a>(
    count: usize,
    files: impl Iterator<Item = (&'a str, u64)>,
) -> Result<u64, TemplateBundleError> {
    use TemplateBundleError::{DuplicatePath, ParentPathConflict, UnsortedPaths};

    check_count(count)?;
    let mut total = 0;
    let mut previous = None;
    let mut folded = HashSet::with_capacity(count);
    for (path, size) in files {
        validate_seed_path(path)?;
        add_size(&mut total, size)?;
        if previous.is_some_and(|prev| prev > path) {
            return Err(UnsortedPaths);
        }
        if !folded.insert(path.to_ascii_lowercase()) {
            return Err(DuplicatePath);
        }
        previous = Some(path);
    }
    // 冲突项不一定相邻，例如 `a`、`a-b`、`a/file`。
    for path in &folded {
        if path
            .match_indices('/')
            .any(|(at, _)| folded.contains(&path[..at]))
        {
            return Err(ParentPathConflict);
        }
    }
    Ok(total)
}

fn take_u32(input: &mut &[u8]) -> Result<usize, TemplateBundleError> {
    let (value, remainder) = input
        .split_first_chunk()
        .ok_or(TemplateBundleError::InvalidEncoding)?;
    *input = remainder;
    Ok(u32::from_be_bytes(*value) as usize)
}

fn take_bytes<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8], TemplateBundleError> {
    let (value, remainder) = input
        .split_at_checked(len)
        .ok_or(TemplateBundleError::InvalidEncoding)?;
    *input = remainder;
    Ok(value)
}

#[cfg(test)]
#[path = "template_bundle_test.rs"]
mod tests;
