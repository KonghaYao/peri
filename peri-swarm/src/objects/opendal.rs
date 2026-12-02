use futures::TryStreamExt as _;
use opendal::layers::{ConcurrentLimitLayer, RetryEvent, RetryLayer, TimeoutLayer};
use opendal::services::S3;
use opendal::{ErrorKind, Operator};
use tracing::instrument::WithSubscriber as _;

#[cfg(unix)]
use super::config::DEFAULT_PREFIX;
use super::config::{Backend, BACKEND_ENV, OBJECT_ROOT_ENV};
#[cfg(unix)]
use super::local::{self, LocalPaths, STAGING_DIRECTORY};
use super::{key_digest, TemplateObjectConfig, TemplateObjectError as Error, TemplateObjectStore};
use crate::config::ConfigError;
use crate::domain::template_bundle::{bundle_sha256, MAX_BUNDLE_BYTES};

pub struct OpenDalTemplateObjectStore {
    operator: Operator,
    prefix: String,
    #[cfg(unix)]
    local: Option<LocalPaths>,
}

impl OpenDalTemplateObjectStore {
    /// 在启动阶段构建一次。Local 会校验并建立私有目录；S3 不预读凭据。
    pub fn open(config: &TemplateObjectConfig) -> Result<Self, ConfigError> {
        match &config.backend {
            Backend::Local {
                root,
                workspace_root,
            } => Self::open_local(root, workspace_root),
            Backend::S3(config) => {
                config.check_scheme()?;
                // 显式传入 endpoint，避免 AWS_ENDPOINT_* 绕过本层的 URL 校验。
                // OpenDAL 0.59.5 的 S3 builder 没有 allow_http 开关；端点 scheme
                // 已由配置层按 allow_http 校验，HTTP 由 reqwest 传输直接支持。
                let mut builder = S3::default()
                    .bucket(&config.bucket)
                    .region(&config.region)
                    .endpoint(&config.endpoint_url());
                if config.virtual_hosted_style {
                    builder = builder.enable_virtual_host_style();
                }
                // 上游 credential provider 和错误上下文可能携带请求信息，不进入宿主日志。
                let operator =
                    tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
                        // 未启用 auto-register-services；仅 S3 需要默认 HTTP transport。
                        opendal::install_default();
                        Operator::new(builder)
                    })
                    .map_err(|_| {
                        ConfigError::invalid(BACKEND_ENV, "cannot initialize the S3 object store")
                    })?;
                Ok(Self {
                    operator: with_layers(operator),
                    prefix: config.prefix.clone(),
                    #[cfg(unix)]
                    local: None,
                })
            }
        }
    }

    #[cfg(unix)]
    fn open_local(
        root: &std::path::Path,
        workspace: &std::path::Path,
    ) -> Result<Self, ConfigError> {
        let paths = LocalPaths::open(root, workspace)
            .map_err(|error| ConfigError::invalid(OBJECT_ROOT_ENV, error.to_string()))?;
        let staging = paths.staging();
        let path_error =
            || ConfigError::invalid(OBJECT_ROOT_ENV, "expected a UTF-8 directory path");
        let builder = opendal::services::Fs::default()
            .root(root.to_str().ok_or_else(path_error)?)
            .atomic_write_dir(staging.to_str().ok_or_else(path_error)?);
        let operator = Operator::new(builder).map_err(|_| {
            ConfigError::invalid(OBJECT_ROOT_ENV, "cannot initialize the local object store")
        })?;
        Ok(Self {
            operator: with_layers(operator),
            prefix: DEFAULT_PREFIX.to_owned(),
            local: Some(paths),
        })
    }

    #[cfg(not(unix))]
    fn open_local(
        _root: &std::path::Path,
        _workspace: &std::path::Path,
    ) -> Result<Self, ConfigError> {
        Err(ConfigError::invalid(
            OBJECT_ROOT_ENV,
            "local object storage requires Unix file permissions",
        ))
    }

    async fn check_local_target(&self, _key: &str) -> Result<(), Error> {
        #[cfg(unix)]
        if let Some(paths) = &self.local {
            paths.check_target(_key, false).await?;
        }
        Ok(())
    }

    async fn put_new(&self, key: &str, bytes: &[u8]) -> Result<(), Error> {
        #[cfg(unix)]
        if let Some(paths) = &self.local {
            let target = paths.check_target(key, true).await?;
            let name = format!("{}.stage", uuid::Uuid::now_v7());
            let stage = paths.staging_path(&name).await?;
            self.operator
                .write(&format!("{STAGING_DIRECTORY}/{name}"), bytes.to_vec())
                .await
                .map_err(map_error)?;
            return local::publish(stage, target).await;
        }

        // 一个 Buffer 走 S3 单 PUT；不用 multipart writer。
        match self
            .operator
            .write_with(key, bytes.to_vec())
            .if_not_exists(true)
            .await
        {
            Ok(_) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConditionNotMatch | ErrorKind::AlreadyExists
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(map_error(error)),
        }
    }

    async fn read(&self, key: &str, digest: &str) -> Result<Vec<u8>, Error> {
        self.check_local_target(key).await?;
        let meta = self.operator.stat(key).await.map_err(map_error)?;
        let size = meta.content_length();
        if size > MAX_BUNDLE_BYTES as u64 {
            return Err(Error::TooLarge);
        }
        if !meta.is_file() || size == 0 {
            return Err(Error::Corrupt);
        }
        // 即使对象在 stat 之后变化，也不会把整个超限对象累加到缓冲区。
        let mut stream = self
            .operator
            .reader(key)
            .await
            .map_err(map_error)?
            .into_bytes_stream(..)
            .await
            .map_err(map_error)?;
        let mut bytes = Vec::with_capacity(size as usize);
        while let Some(chunk) = stream.try_next().await.map_err(map_read_error)? {
            if chunk.len() > MAX_BUNDLE_BYTES - bytes.len() {
                return Err(Error::TooLarge);
            }
            if chunk.len() > size as usize - bytes.len() {
                return Err(Error::Corrupt);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != size || bundle_sha256(&bytes) != digest {
            return Err(Error::Corrupt);
        }
        Ok(bytes)
    }

    async fn put(&self, key: &str, bytes: &[u8]) -> Result<(), Error> {
        let digest = key_digest(&self.prefix, key)?;
        if bytes.len() > MAX_BUNDLE_BYTES {
            return Err(Error::TooLarge);
        }
        if bytes.is_empty() || bundle_sha256(bytes) != digest {
            return Err(Error::Corrupt);
        }
        let stored = match self.read(key, digest).await {
            Err(Error::NotFound) => {
                self.put_new(key, bytes).await?;
                self.read(key, digest).await
            }
            result => result,
        }
        .map_err(|error| match error {
            Error::TooLarge => Error::Corrupt,
            error => error,
        })?;
        if stored != bytes {
            return Err(Error::Corrupt);
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl TemplateObjectStore for OpenDalTemplateObjectStore {
    fn key_prefix(&self) -> &str {
        &self.prefix
    }

    async fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<(), Error> {
        self.put(key, bytes)
            .with_subscriber(tracing::Dispatch::none())
            .await
    }

    async fn get_bounded(&self, key: &str) -> Result<Vec<u8>, Error> {
        self.read(key, key_digest(&self.prefix, key)?)
            .with_subscriber(tracing::Dispatch::none())
            .await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        key_digest(&self.prefix, key)?;
        async {
            self.check_local_target(key).await?;
            self.operator.delete(key).await.map_err(map_error)
        }
        .with_subscriber(tracing::Dispatch::none())
        .await
        .or_else(|error| {
            if error == Error::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })
    }
}

fn with_layers(operator: Operator) -> Operator {
    operator
        .layer(TimeoutLayer::new())
        .layer(RetryLayer::new().with_notify(|_: RetryEvent<'_>| {}))
        .layer(ConcurrentLimitLayer::new(16))
}

fn map_read_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound,
        std::io::ErrorKind::PermissionDenied => Error::Permission,
        std::io::ErrorKind::UnexpectedEof => Error::Corrupt,
        _ => Error::Unavailable,
    }
}

fn map_error(error: opendal::Error) -> Error {
    match error.kind() {
        ErrorKind::NotFound => Error::NotFound,
        ErrorKind::PermissionDenied => Error::Permission,
        ErrorKind::IsADirectory | ErrorKind::NotADirectory | ErrorKind::RangeNotSatisfied => {
            Error::Corrupt
        }
        _ => Error::Unavailable,
    }
}
