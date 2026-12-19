//! Session artifact storage configuration (`PERI_SWARM_ARTIFACT_*`).
//!
//! Artifact bytes live in OpenDAL: a filesystem root (Mini) or an S3-compatible
//! bucket (Cluster). PostgreSQL stores only the approved nine metadata columns,
//! so every deployment that enables artifacts must name a blob backend. An
//! unset [`BACKEND_ENV`] leaves artifact routes at `503 storage_unavailable`;
//! a set backend with missing or invalid settings fails startup instead of
//! silently disabling the feature.
//!
//! Credentials follow the Vault convention: the selector names another
//! variable, and only that target's value is read. Neither the selector nor the
//! resolved value is ever rendered in `Debug` or error text.

use std::path::{Component, PathBuf};
use std::time::Duration;

use zeroize::Zeroizing;

use super::{optional_env_name, optional_non_empty, parse_env_switch, ConfigError};

pub const BACKEND_ENV: &str = "PERI_SWARM_ARTIFACT_BACKEND";
pub const ROOT_ENV: &str = "PERI_SWARM_ARTIFACT_ROOT";
pub const STAGING_DIR_ENV: &str = "PERI_SWARM_ARTIFACT_STAGING_DIR";
pub const MAX_FILE_BYTES_ENV: &str = "PERI_SWARM_ARTIFACT_MAX_FILE_BYTES";
pub const READ_CONCURRENCY_ENV: &str = "PERI_SWARM_ARTIFACT_READ_CONCURRENCY";
pub const IO_TIMEOUT_MS_ENV: &str = "PERI_SWARM_ARTIFACT_IO_TIMEOUT_MS";

pub const S3_BUCKET_ENV: &str = "PERI_SWARM_ARTIFACT_S3_BUCKET";
pub const S3_REGION_ENV: &str = "PERI_SWARM_ARTIFACT_S3_REGION";
pub const S3_ENDPOINT_ENV: &str = "PERI_SWARM_ARTIFACT_S3_ENDPOINT";
pub const S3_PREFIX_ENV: &str = "PERI_SWARM_ARTIFACT_S3_PREFIX";
pub const S3_FORCE_PATH_STYLE_ENV: &str = "PERI_SWARM_ARTIFACT_S3_FORCE_PATH_STYLE";
pub const S3_ACCESS_KEY_ENV: &str = "PERI_SWARM_ARTIFACT_S3_ACCESS_KEY_ID_ENV";
pub const S3_SECRET_KEY_ENV: &str = "PERI_SWARM_ARTIFACT_S3_SECRET_ACCESS_KEY_ENV";
pub const S3_SESSION_TOKEN_ENV: &str = "PERI_SWARM_ARTIFACT_S3_SESSION_TOKEN_ENV";

const DEFAULT_S3_ACCESS_KEY_ENV: &str = "AWS_ACCESS_KEY_ID";
const DEFAULT_S3_SECRET_KEY_ENV: &str = "AWS_SECRET_ACCESS_KEY";

/// Default upload bound: 100 MiB. The bound is enforced while streaming; the
/// staging file never grows past it.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Default live `stat` fan-out for one artifact list page.
pub const DEFAULT_READ_CONCURRENCY: u32 = 8;
pub const MAX_READ_CONCURRENCY: u32 = 64;
/// Default per-operation blob store timeout.
pub const DEFAULT_IO_TIMEOUT_MS: u64 = 10_000;
pub const MAX_IO_TIMEOUT_MS: u64 = 120_000;

/// One selector variable must not name another selector or artifact setting.
fn dedicated_secret_target(name: &str) -> bool {
    !matches!(
        name,
        BACKEND_ENV
            | ROOT_ENV
            | STAGING_DIR_ENV
            | MAX_FILE_BYTES_ENV
            | READ_CONCURRENCY_ENV
            | IO_TIMEOUT_MS_ENV
            | S3_BUCKET_ENV
            | S3_REGION_ENV
            | S3_ENDPOINT_ENV
            | S3_PREFIX_ENV
            | S3_FORCE_PATH_STYLE_ENV
            | S3_ACCESS_KEY_ENV
            | S3_SECRET_KEY_ENV
            | S3_SESSION_TOKEN_ENV
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsArtifactsConfig {
    /// Absolute filesystem root handed to OpenDAL. The CAS keys live below it.
    pub root: PathBuf,
}

#[derive(Clone)]
pub struct S3ArtifactsConfig {
    pub bucket: String,
    pub region: String,
    /// Explicit endpoint for S3-compatible services; `None` uses AWS.
    pub endpoint: Option<String>,
    /// Key prefix inside the bucket (`root` in OpenDAL).
    pub prefix: Option<String>,
    /// Default `true`: path-style addressing, which S3-compatible services need.
    pub force_path_style: bool,
    pub access_key_id: Zeroizing<String>,
    pub secret_access_key: Zeroizing<String>,
    pub session_token: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for S3ArtifactsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Credential values and their source variable names never enter Debug.
        f.debug_struct("S3ArtifactsConfig")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("prefix", &self.prefix)
            .field("force_path_style", &self.force_path_style)
            .field("credentials_configured", &true)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub enum ArtifactsBackend {
    Fs(FsArtifactsConfig),
    S3(S3ArtifactsConfig),
}

impl ArtifactsBackend {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Fs(_) => "fs",
            Self::S3(_) => "s3",
        }
    }
}

/// Parsed artifact storage settings. `Debug` never prints credentials.
#[derive(Clone, Debug)]
pub struct ArtifactsConfig {
    pub backend: ArtifactsBackend,
    /// Local directory where uploads spool while their SHA-256 is computed.
    pub staging_dir: PathBuf,
    pub max_file_bytes: u64,
    pub read_concurrency: u32,
    pub io_timeout: Duration,
}

impl ArtifactsConfig {
    /// Parse from the shared environment lookup.
    ///
    /// Returns `None` when [`BACKEND_ENV`] is unset and no other artifact
    /// variable is present; a stray artifact variable without a backend is a
    /// configuration error instead of a silent no-op.
    pub fn from_env_map(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let Some(backend) = optional_non_empty(lookup(BACKEND_ENV), BACKEND_ENV)? else {
            reject_orphan_settings(lookup)?;
            return Ok(None);
        };
        let max_file_bytes = parse_bounded_u64(
            lookup(MAX_FILE_BYTES_ENV),
            MAX_FILE_BYTES_ENV,
            DEFAULT_MAX_FILE_BYTES,
            MAX_MAX_FILE_BYTES,
        )?;
        let read_concurrency = parse_bounded_u64(
            lookup(READ_CONCURRENCY_ENV),
            READ_CONCURRENCY_ENV,
            u64::from(DEFAULT_READ_CONCURRENCY),
            u64::from(MAX_READ_CONCURRENCY),
        )? as u32;
        let io_timeout_ms = parse_bounded_u64(
            lookup(IO_TIMEOUT_MS_ENV),
            IO_TIMEOUT_MS_ENV,
            DEFAULT_IO_TIMEOUT_MS,
            MAX_IO_TIMEOUT_MS,
        )?;
        let (backend, staging_dir) = match backend.as_str() {
            "fs" => {
                let root_raw = lookup(ROOT_ENV).ok_or(ConfigError::MissingEnv(ROOT_ENV))?;
                let root = parse_absolute_directory(root_raw, ROOT_ENV)?;
                let staging_dir = match lookup(STAGING_DIR_ENV) {
                    Some(value) => parse_absolute_directory(value, STAGING_DIR_ENV)?,
                    None => root.join(".staging"),
                };
                (
                    ArtifactsBackend::Fs(FsArtifactsConfig { root }),
                    staging_dir,
                )
            }
            "s3" => {
                if !cfg!(feature = "artifacts-s3") {
                    return Err(ConfigError::invalid(
                        BACKEND_ENV,
                        "s3 requires a build with the `artifacts-s3` feature",
                    ));
                }
                let staging_raw =
                    lookup(STAGING_DIR_ENV).ok_or(ConfigError::MissingEnv(STAGING_DIR_ENV))?;
                let staging_dir = parse_absolute_directory(staging_raw, STAGING_DIR_ENV)?;
                let s3 = parse_s3(lookup)?;
                (ArtifactsBackend::S3(s3), staging_dir)
            }
            other => {
                return Err(ConfigError::invalid(
                    BACKEND_ENV,
                    format!("expected fs or s3, got `{other}`"),
                ));
            }
        };
        Ok(Some(Self {
            backend,
            staging_dir,
            max_file_bytes,
            read_concurrency,
            io_timeout: Duration::from_millis(io_timeout_ms),
        }))
    }
}

fn reject_orphan_settings(lookup: &impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
    for variable in [
        ROOT_ENV,
        STAGING_DIR_ENV,
        MAX_FILE_BYTES_ENV,
        READ_CONCURRENCY_ENV,
        IO_TIMEOUT_MS_ENV,
        S3_BUCKET_ENV,
        S3_REGION_ENV,
        S3_ENDPOINT_ENV,
        S3_PREFIX_ENV,
        S3_FORCE_PATH_STYLE_ENV,
        S3_ACCESS_KEY_ENV,
        S3_SECRET_KEY_ENV,
        S3_SESSION_TOKEN_ENV,
    ] {
        if lookup(variable).is_some() {
            return Err(ConfigError::invalid(
                BACKEND_ENV,
                format!("{variable} is set but no artifact backend is configured"),
            ));
        }
    }
    Ok(())
}

fn parse_bounded_u64(
    value: Option<String>,
    variable: &'static str,
    default: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    match value {
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|parsed| *parsed > 0 && *parsed <= max)
            .ok_or_else(|| ConfigError::invalid(variable, format!("expected 1..={max}"))),
        None => Ok(default),
    }
}

fn parse_absolute_directory(value: String, variable: &'static str) -> Result<PathBuf, ConfigError> {
    if value.contains('\0') {
        return Err(ConfigError::invalid(variable, "must not contain NUL bytes"));
    }
    let path = PathBuf::from(&value);
    if !path.is_absolute() {
        return Err(ConfigError::invalid(variable, "must be an absolute path"));
    }
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(ConfigError::invalid(
            variable,
            "must not contain `..` components",
        ));
    }
    if path.components().count() == 1 {
        return Err(ConfigError::invalid(
            variable,
            "must name a dedicated directory, not the filesystem root",
        ));
    }
    Ok(path)
}

fn parse_s3(lookup: &impl Fn(&str) -> Option<String>) -> Result<S3ArtifactsConfig, ConfigError> {
    let bucket = lookup(S3_BUCKET_ENV)
        .filter(|value| !value.trim().is_empty())
        .ok_or(ConfigError::MissingEnv(S3_BUCKET_ENV))?;
    if bucket.chars().count() > 255 || bucket.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ConfigError::invalid(
            S3_BUCKET_ENV,
            "must be at most 255 non-whitespace characters",
        ));
    }
    let region = lookup(S3_REGION_ENV)
        .filter(|value| !value.trim().is_empty())
        .ok_or(ConfigError::MissingEnv(S3_REGION_ENV))?;
    if region.chars().count() > 64 || region.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ConfigError::invalid(
            S3_REGION_ENV,
            "must be at most 64 non-whitespace characters",
        ));
    }
    let endpoint = match optional_non_empty(lookup(S3_ENDPOINT_ENV), S3_ENDPOINT_ENV)? {
        Some(value) => Some(validate_endpoint(&value)?),
        None => None,
    };
    let prefix = match optional_non_empty(lookup(S3_PREFIX_ENV), S3_PREFIX_ENV)? {
        Some(value) => validate_prefix(&value)?,
        None => None,
    };
    let force_path_style = if lookup(S3_FORCE_PATH_STYLE_ENV).is_some() {
        parse_env_switch(lookup, S3_FORCE_PATH_STYLE_ENV)?
    } else {
        true
    };

    let access_env = optional_env_name(lookup(S3_ACCESS_KEY_ENV), S3_ACCESS_KEY_ENV)?
        .unwrap_or_else(|| DEFAULT_S3_ACCESS_KEY_ENV.to_owned());
    let secret_env = optional_env_name(lookup(S3_SECRET_KEY_ENV), S3_SECRET_KEY_ENV)?
        .unwrap_or_else(|| DEFAULT_S3_SECRET_KEY_ENV.to_owned());
    if access_env == secret_env {
        return Err(ConfigError::invalid(
            S3_SECRET_KEY_ENV,
            "must name a different variable from the access key id",
        ));
    }
    let access_key_id = read_secret(lookup, &access_env, S3_ACCESS_KEY_ENV)?;
    let secret_access_key = read_secret(lookup, &secret_env, S3_SECRET_KEY_ENV)?;
    let session_token = match optional_env_name(lookup(S3_SESSION_TOKEN_ENV), S3_SESSION_TOKEN_ENV)?
    {
        Some(name) => Some(read_secret(lookup, &name, S3_SESSION_TOKEN_ENV)?),
        None => None,
    };
    Ok(S3ArtifactsConfig {
        bucket,
        region,
        endpoint,
        prefix,
        force_path_style,
        access_key_id,
        secret_access_key,
        session_token,
    })
}

fn validate_endpoint(value: &str) -> Result<String, ConfigError> {
    let url = url::Url::parse(value)
        .map_err(|_| ConfigError::invalid(S3_ENDPOINT_ENV, "expected a URL"))?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(ConfigError::invalid(
            S3_ENDPOINT_ENV,
            "expected an http or https URL with a host",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::invalid(
            S3_ENDPOINT_ENV,
            "embedded credentials are not allowed",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ConfigError::invalid(
            S3_ENDPOINT_ENV,
            "query and fragment are not allowed",
        ));
    }
    Ok(value.to_owned())
}

fn validate_prefix(value: &str) -> Result<Option<String>, ConfigError> {
    let trimmed = value.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ConfigError::invalid(
            S3_PREFIX_ENV,
            "must not contain control characters",
        ));
    }
    if trimmed
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(ConfigError::invalid(
            S3_PREFIX_ENV,
            "must name a clean key prefix",
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn read_secret(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    selector: &'static str,
) -> Result<Zeroizing<String>, ConfigError> {
    if !dedicated_secret_target(name) {
        return Err(ConfigError::invalid(
            selector,
            "must name a dedicated secret variable",
        ));
    }
    let value = lookup(name).map(Zeroizing::new).ok_or_else(|| {
        ConfigError::invalid(
            selector,
            "the selected credential variable is not set or is not UTF-8",
        )
    })?;
    if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ConfigError::invalid(
            selector,
            "the selected credential must be non-empty and contain no whitespace",
        ));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "config_artifacts_test.rs"]
mod tests;
