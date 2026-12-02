use async_trait::async_trait;

use crate::domain::{ResourceWindow, TemplateArtifact, TemplatePatch, TemplateRow};
use crate::objects::{TemplateObjectError, TemplateObjectStore};

use super::StoreError;

/// 服务层已规范化的替换版本。正文只交给对象端口，永不进入数据库写入参数。
pub struct TemplateReplacement<'a> {
    pub artifact: TemplateArtifact,
    pub object: Option<(&'a dyn TemplateObjectStore, &'a [u8])>,
}

impl TemplateReplacement<'_> {
    /// 必须在对应模板的写锁下调用；只在对象校验成功后返回新的持久行。
    pub(crate) async fn apply_to(
        self,
        row: &mut TemplateRow,
    ) -> Result<Option<String>, StoreError> {
        let old = std::mem::replace(&mut row.artifact, self.artifact);
        row.validate().map_err(|_| TemplateObjectError::Corrupt)?;
        match self.object {
            Some((store, bytes)) if !row.artifact.blob_key.is_empty() => {
                store.put_if_absent(&row.artifact.blob_key, bytes).await?;
            }
            None if row.artifact.blob_key.is_empty() => {}
            _ => return Err(TemplateObjectError::Unavailable.into()),
        }
        Ok(
            (!old.blob_key.is_empty() && old.blob_key != row.artifact.blob_key)
                .then_some(old.blob_key),
        )
    }
}

/// Persistence of reusable environment templates.
#[async_trait]
pub trait TemplateStore: Send + Sync {
    async fn create_template(&self, row: TemplateRow) -> Result<(), StoreError>;
    async fn get_template(&self, id: &str) -> Result<Option<TemplateRow>, StoreError>;
    /// Id keyset page; returns at most `window.limit + 1` rows.
    async fn list_templates(&self, window: &ResourceWindow)
        -> Result<Vec<TemplateRow>, StoreError>;
    /// Apply a patch and return the row with its new `updated_at`.
    async fn update_template(
        &self,
        id: &str,
        patch: TemplatePatch,
    ) -> Result<TemplateRow, StoreError> {
        self.update_template_with_files(id, patch, None)
            .await
            .map(|(row, _)| row)
    }

    /// 在持有模板行锁时验证对象并更新。返回新行以及可尝试清理的旧 key。
    async fn update_template_with_files(
        &self,
        id: &str,
        patch: TemplatePatch,
        replacement: Option<TemplateReplacement<'_>>,
    ) -> Result<(TemplateRow, Option<String>), StoreError>;

    /// 在同一写锁下确认 key 未被重新引用，再清理。只用于已提交更新的旧对象。
    async fn delete_retired_template_object(
        &self,
        id: &str,
        key: &str,
        objects: &dyn TemplateObjectStore,
    ) -> Result<(), StoreError>;

    /// 仅在删除成功后返回对象 key；被约束拒绝或结果不明时不清理。
    async fn delete_template(&self, id: &str) -> Result<String, StoreError>;
}
