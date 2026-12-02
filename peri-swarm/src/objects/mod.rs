//! 对象存储端口只传输确定性 bundle，不关心 DB 行或部署后端。

mod config;
#[cfg(unix)]
mod local;
mod opendal;

pub use config::TemplateObjectConfig;
pub use opendal::OpenDalTemplateObjectStore;

use crate::domain::template_bundle::{is_sha256, is_template_object_key};

const MAX_KEY_BYTES: usize = 512;

pub(crate) fn open_configured(
    workspace_root: &std::path::Path,
) -> Result<std::sync::Arc<dyn TemplateObjectStore>, crate::config::ConfigError> {
    let config =
        TemplateObjectConfig::from_env_map(workspace_root, |name| std::env::var(name).ok())?;
    Ok(std::sync::Arc::new(OpenDalTemplateObjectStore::open(
        &config,
    )?))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TemplateObjectError {
    #[error("template object not found")]
    NotFound,
    #[error("template object store unavailable")]
    Unavailable,
    #[error("template object is too large")]
    TooLarge,
    #[error("template object is corrupt")]
    Corrupt,
    #[error("template object store permission denied")]
    Permission,
    #[error("invalid template object key")]
    InvalidKey,
}

#[async_trait::async_trait]
pub trait TemplateObjectStore: Send + Sync {
    /// 持久 key 的前缀。Local 与默认 S3 配置使用同一前缀。
    fn key_prefix(&self) -> &str {
        config::DEFAULT_PREFIX
    }

    /// 已存在的对象必须逐字节相同；损坏的对象不可被覆盖。
    async fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<(), TemplateObjectError>;

    /// 有界读取，并核对 key 末尾的容器摘要。
    async fn get_bounded(&self, key: &str) -> Result<Vec<u8>, TemplateObjectError>;

    /// 对不存在的对象也成功。
    async fn delete(&self, key: &str) -> Result<(), TemplateObjectError>;
}

fn safe_relative_path(value: &str, max_bytes: usize) -> bool {
    fn lower_alnum(byte: u8) -> bool {
        byte.is_ascii_lowercase() || byte.is_ascii_digit()
    }

    value.len() <= max_bytes
        && value.bytes().next().is_some_and(lower_alnum)
        && value
            .bytes()
            .all(|c| lower_alnum(c) || matches!(c, b'.' | b'_' | b'-' | b'/'))
        && !value.contains("..")
        && value.split('/').all(|part| !part.is_empty() && part != ".")
}

/// 校验持久 key 的存储安全形状；对象层不生成、不解释模板资源 ID。
fn key_digest<'a>(prefix: &str, key: &'a str) -> Result<&'a str, TemplateObjectError> {
    if !safe_relative_path(key, MAX_KEY_BYTES) {
        return Err(TemplateObjectError::InvalidKey);
    }
    let (template, name) = key
        .strip_prefix(prefix)
        .and_then(|path| path.strip_prefix('/'))
        .and_then(|path| path.split_once('/'))
        .ok_or(TemplateObjectError::InvalidKey)?;
    // `<template_id>` 的身份规则由调用方持有；这里只校验段结构。
    if template.is_empty() {
        return Err(TemplateObjectError::InvalidKey);
    }
    name.strip_suffix(".bundle")
        .filter(|digest| is_sha256(digest))
        .filter(|digest| is_template_object_key(key, digest))
        .ok_or(TemplateObjectError::InvalidKey)
}

#[cfg(test)]
#[path = "template_object_store_test.rs"]
mod tests;
