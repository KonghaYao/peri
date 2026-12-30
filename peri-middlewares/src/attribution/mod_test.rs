//! Tests for mod_attrib

use super::async_trait;

#[tokio::test]
async fn default_reader_branch_is_unavailable() {
    struct TextOnlyReader;
    #[async_trait]
    impl crate::workspace_io::WorkspaceFileReader for TextOnlyReader {
        async fn read_text(
            &self,
            _path: &std::path::Path,
        ) -> Result<String, crate::workspace_io::WorkspaceReadError> {
            Ok("text".into())
        }
    }
    assert_eq!(
        crate::workspace_io::WorkspaceFileReader::current_branch(&TextOnlyReader).await,
        Err(crate::workspace_io::WorkspaceReadError::Unavailable)
    );
}
