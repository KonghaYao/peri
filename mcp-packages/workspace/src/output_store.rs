use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use parking_lot::Mutex;
use peri_acp_types::workspace_execution::WorkspaceLease;
use peri_acp_types::workspace_output::{StoreOutputRequest, StoredOutput};
use rmcp::model::CustomResult;
use rmcp::ErrorData as McpError;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) struct OutputStore {
    authority: Uuid,
    directory: PathBuf,
    artifacts: Mutex<HashMap<String, PathBuf>>,
    remote: Mutex<HashMap<String, String>>,
}

impl Default for OutputStore {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputStore {
    pub(crate) fn new() -> Self {
        let authority = Uuid::new_v4();
        Self {
            authority,
            directory: std::env::temp_dir().join(format!("peri-mcp-output-{authority}")),
            artifacts: Mutex::new(HashMap::new()),
            remote: Mutex::default(),
        }
    }

    pub(crate) async fn store_remote(
        &self,
        view: &WorkspaceLease,
        input: StoreOutputRequest,
        cancel: CancellationToken,
    ) -> Result<CustomResult, McpError> {
        let error = || McpError::internal_error("target output persistence failed", None);
        let path = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(error()),
            result = peri_mcp_common::workspace::persist(view, &input.content) => result.map_err(|_| error())?,
        };
        let uri = format!("peri-output://{}/{}", self.authority, Uuid::new_v4());
        let data = serde_json::to_value(StoredOutput {
            uri: uri.clone(),
            path: path.clone(),
            byte_length: input.content.len() as u64,
        })
        .map_err(|_| error())?;
        self.remote.lock().insert(uri, path);
        Ok(CustomResult::new(data))
    }

    pub(crate) async fn read_remote(
        &self,
        view: &WorkspaceLease,
        uri: &str,
    ) -> Result<String, McpError> {
        let path =
            self.remote.lock().get(uri).cloned().ok_or_else(|| {
                McpError::invalid_params("unknown workspace output resource", None)
            })?;
        peri_mcp_common::workspace::read_text(view, &path, 4 * 1024 * 1024)
            .await
            .map_err(|_| McpError::internal_error("target output read failed", None))
    }

    pub(crate) fn store(&self, request: StoreOutputRequest) -> Result<CustomResult, McpError> {
        self.write(request)
            .map(CustomResult::new)
            .map_err(|_| McpError::internal_error("workspace output persistence failed", None))
    }

    fn write(&self, request: StoreOutputRequest) -> Result<serde_json::Value, std::io::Error> {
        let mut artifacts = self.artifacts.lock();
        if artifacts.is_empty() && !self.directory.exists() {
            #[cfg(unix)]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(not(unix))]
            let builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&self.directory)?;
        }
        let artifact = Uuid::new_v4();
        let file_path = self.directory.join(format!("{artifact}.txt"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&file_path)?;
        if let Err(error) = file
            .write_all(request.content.as_bytes())
            .and_then(|_| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&file_path);
            return Err(error);
        }
        let uri = format!("peri-output://{}/{artifact}", self.authority);
        let output = StoredOutput {
            uri: uri.clone(),
            path: file_path.to_string_lossy().into_owned(),
            byte_length: request.content.len() as u64,
        };
        let value = serde_json::to_value(output)?;
        artifacts.insert(uri, file_path);
        Ok(value)
    }

    pub(crate) fn read(&self, uri: &str) -> Result<String, McpError> {
        let file_path =
            self.artifacts.lock().get(uri).cloned().ok_or_else(|| {
                McpError::invalid_params("unknown workspace output resource", None)
            })?;
        std::fs::read_to_string(file_path)
            .map_err(|_| McpError::internal_error("workspace output read failed", None))
    }
}

#[cfg(test)]
#[path = "output_store_test.rs"]
mod tests;
