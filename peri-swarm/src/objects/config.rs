use std::path::{Component, Path, PathBuf};

use url::Url;

use super::safe_relative_path;
use crate::config::{ConfigError, SwarmConfig};

pub(super) const BACKEND_ENV: &str = "PERI_SWARM_TEMPLATE_BACKEND";
pub(super) const OBJECT_ROOT_ENV: &str = "PERI_SWARM_TEMPLATE_OBJECT_ROOT";
const BUCKET_ENV: &str = "PERI_SWARM_TEMPLATE_S3_BUCKET";
const REGION_ENV: &str = "PERI_SWARM_TEMPLATE_S3_REGION";
const ENDPOINT_ENV: &str = "PERI_SWARM_TEMPLATE_S3_ENDPOINT";
const PREFIX_ENV: &str = "PERI_SWARM_TEMPLATE_S3_PREFIX";
const VIRTUAL_HOSTED_STYLE_ENV: &str = "PERI_SWARM_TEMPLATE_S3_VIRTUAL_HOSTED_STYLE";
const ALLOW_HTTP_ENV: &str = "PERI_SWARM_TEMPLATE_S3_ALLOW_HTTP";
pub(super) const DEFAULT_PREFIX: &str = "peri-swarm/templates/v1";

/// 对象存储的部署配置。不持有任何凭据；Debug 也不输出 URL 或路径。
#[derive(Clone)]
pub struct TemplateObjectConfig {
    pub(super) backend: Backend,
}

#[derive(Clone)]
pub(super) enum Backend {
    Local {
        root: PathBuf,
        workspace_root: PathBuf,
    },
    S3(S3Config),
}

#[derive(Clone)]
pub(super) struct S3Config {
    pub(super) bucket: String,
    pub(super) region: String,
    pub(super) endpoint: Option<Url>,
    pub(super) prefix: String,
    pub(super) virtual_hosted_style: bool,
    pub(super) allow_http: bool,
}

impl std::fmt::Debug for TemplateObjectConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = match self.backend {
            Backend::Local { .. } => "local",
            Backend::S3(_) => "s3",
        };
        f.debug_struct("TemplateObjectConfig")
            .field("backend", &backend)
            .finish_non_exhaustive()
    }
}

impl TemplateObjectConfig {
    pub fn from_env(config: &SwarmConfig) -> Result<Self, ConfigError> {
        Self::from_env_map(config.workspace_root(), |name| std::env::var(name).ok())
    }

    /// 与已有 Swarm 配置共用 workspace root；测试可注入 lookup 而不修改进程环境。
    pub fn from_env_map(
        workspace_root: &Path,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let lookup = |name: &str| lookup(name).filter(|value| !value.is_empty());
        let backend = match lookup(BACKEND_ENV).as_deref() {
            None | Some("local") => {
                if !normalized_absolute(workspace_root) {
                    return Err(ConfigError::invalid(
                        crate::config::WORKSPACE_ROOT_ENV,
                        "expected a normalized absolute workspace root",
                    ));
                }
                let root = match lookup(OBJECT_ROOT_ENV) {
                    Some(value) => PathBuf::from(value),
                    None => workspace_root
                        .parent()
                        .filter(|parent| parent.is_absolute() && parent.parent().is_some())
                        .ok_or_else(|| {
                            ConfigError::invalid(
                                OBJECT_ROOT_ENV,
                                "set an explicit root outside the workspace",
                            )
                        })?
                        .join("template-objects"),
                };
                if root.parent().is_none()
                    || !normalized_absolute(&root)
                    || root.starts_with(workspace_root)
                {
                    return Err(ConfigError::invalid(
                        OBJECT_ROOT_ENV,
                        "set a normalized absolute directory outside the workspace",
                    ));
                }
                Backend::Local {
                    root,
                    workspace_root: workspace_root.to_owned(),
                }
            }
            Some("s3") => Backend::S3(S3Config::parse(lookup)?),
            Some(_) => return Err(ConfigError::invalid(BACKEND_ENV, "expected local or s3")),
        };
        Ok(Self { backend })
    }

    /// prefix 是持久 key 的组成部分，不用 OpenDAL 的逻辑 root 隐式拼接。
    #[must_use]
    pub fn key_prefix(&self) -> &str {
        match &self.backend {
            Backend::Local { .. } => DEFAULT_PREFIX,
            Backend::S3(config) => &config.prefix,
        }
    }
}

impl S3Config {
    fn parse(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let bucket = lookup(BUCKET_ENV).ok_or(ConfigError::MissingEnv(BUCKET_ENV))?;
        if !bucket
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
        {
            return Err(ConfigError::invalid(
                BUCKET_ENV,
                "expected an S3 bucket name",
            ));
        }
        let region = lookup(REGION_ENV).ok_or(ConfigError::MissingEnv(REGION_ENV))?;
        if !region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(ConfigError::invalid(
                REGION_ENV,
                "expected a signing region",
            ));
        }
        let allow_http = parse_switch(lookup(ALLOW_HTTP_ENV), ALLOW_HTTP_ENV)?;
        let endpoint = lookup(ENDPOINT_ENV)
            .map(|value| parse_endpoint(&value, allow_http))
            .transpose()?;
        let prefix = lookup(PREFIX_ENV).unwrap_or_else(|| DEFAULT_PREFIX.to_owned());
        if !safe_relative_path(&prefix, 128) {
            return Err(ConfigError::invalid(
                PREFIX_ENV,
                "expected a safe relative prefix of at most 128 bytes",
            ));
        }
        Ok(Self {
            bucket,
            region,
            endpoint,
            prefix,
            virtual_hosted_style: parse_switch(
                lookup(VIRTUAL_HOSTED_STYLE_ENV),
                VIRTUAL_HOSTED_STYLE_ENV,
            )?,
            allow_http,
        })
    }

    /// 自定义 endpoint 优先；否则固定使用区域端点，避免 us-east-1 之外的全局端点重定向。
    pub(super) fn endpoint_url(&self) -> String {
        self.endpoint.as_ref().map_or_else(
            || {
                let mut parts = self.region.split('-');
                let suffix = match (parts.next(), parts.next()) {
                    (Some("cn"), _) => "amazonaws.com.cn",
                    (Some("eusc"), _) => "amazonaws.eu",
                    (Some("us"), Some("iso")) => "c2s.ic.gov",
                    (Some("us"), Some("isob")) => "sc2s.sgov.gov",
                    (Some("eu"), Some("isoe")) => "cloud.adc-e.uk",
                    (Some("us"), Some("isof")) => "csp.hci.ic.gov",
                    _ => "amazonaws.com",
                };
                format!("https://s3.{}.{suffix}", self.region)
            },
            ToString::to_string,
        )
    }

    /// OpenDAL 0.59.5 has no S3 `allow_http` switch, so this is the single
    /// enforcement point for the scheme policy. The builder receives the
    /// already-validated endpoint unchanged.
    pub(super) fn check_scheme(&self) -> Result<(), ConfigError> {
        if self
            .endpoint
            .as_ref()
            .is_some_and(|url| url.scheme() == "http" && !self.allow_http)
        {
            return Err(ConfigError::invalid(
                ENDPOINT_ENV,
                "HTTP endpoints require PERI_SWARM_TEMPLATE_S3_ALLOW_HTTP=1",
            ));
        }
        Ok(())
    }
}

fn parse_switch(value: Option<String>, variable: &'static str) -> Result<bool, ConfigError> {
    match value.as_deref() {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(ConfigError::invalid(variable, "expected 0 or 1")),
    }
}

fn parse_endpoint(value: &str, allow_http: bool) -> Result<Url, ConfigError> {
    let invalid = || {
        ConfigError::invalid(ENDPOINT_ENV, "expected an absolute HTTPS URL without credentials, query or fragment (HTTP requires opt-in)")
    };
    let (_, authority_and_path) = value.split_once("://").ok_or_else(invalid)?;
    let url = Url::parse(value).map_err(|_| invalid())?;
    if authority_and_path.starts_with(['/', '\\'])
        || !(url.scheme() == "https" || allow_http && url.scheme() == "http")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

fn normalized_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
}
