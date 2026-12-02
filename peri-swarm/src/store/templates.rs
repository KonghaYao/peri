use async_trait::async_trait;

use crate::domain::{ResourceWindow, TemplatePatch, TemplateRow};

use super::StoreError;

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
    ) -> Result<TemplateRow, StoreError>;
    async fn delete_template(&self, id: &str) -> Result<(), StoreError>;
}
