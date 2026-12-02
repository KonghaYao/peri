use async_trait::async_trait;

use super::{StoreError, SwarmBindingRow};
use crate::domain::template_bundle::{
    is_sha256, validate_manifest, TemplateManifestEntry, EMPTY_SEED_SHA256,
};

pub(crate) const TEMPLATE_ENVIRONMENT_PREFIX: &str = "env_tpl_";

/// 发布时的不可变快照。没有模板对象引用，也没有 seed 正文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnvironmentApplicationRow {
    pub logical_env_id: String,
    pub environment_template_id: String,
    pub seed_sha256: String,
    pub files: Vec<TemplateManifestEntry>,
}

impl EnvironmentApplicationRow {
    pub(crate) fn validate(&self) -> Result<(), StoreError> {
        if !self.logical_env_id.starts_with(TEMPLATE_ENVIRONMENT_PREFIX)
            || !(1..=64).contains(&self.environment_template_id.len())
            || !is_sha256(&self.seed_sha256)
            || (self.files.is_empty() && self.seed_sha256 != EMPTY_SEED_SHA256)
            || validate_manifest(&self.files).is_err()
        {
            return Err(StoreError::Unavailable(
                "invalid environment application snapshot".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_new_binding(&self, binding: &SwarmBindingRow) -> Result<(), StoreError> {
        self.validate()?;
        if binding.logical_env_id != self.logical_env_id
            || !binding.logical_id.is_empty()
            || binding.last_run_id.is_some()
        {
            return Err(StoreError::Unavailable(
                "invalid standalone application binding".into(),
            ));
        }
        Ok(())
    }
}

/// 只有确定未提交的写入允许桥端补偿。
#[derive(Debug, thiserror::Error)]
pub enum ApplicationWriteError {
    #[error("environment application did not commit")]
    NotCommitted,
    #[error("environment application commit outcome is unknown")]
    Unconfirmed,
}

#[async_trait]
pub trait EnvironmentApplicationStore: Send + Sync {
    /// 插入绑定及快照，冲突不覆盖；两个事实必须同一个事务提交。
    async fn create_application(
        &self,
        binding: &SwarmBindingRow,
        application: &EnvironmentApplicationRow,
    ) -> Result<(), ApplicationWriteError>;
    async fn get_application(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<EnvironmentApplicationRow>, StoreError>;
}
