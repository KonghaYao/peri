//! Sandbox v1 wire projection. The Swarm deployment retains the outer API.

use base64::Engine;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;

pub(super) fn sandbox_id(environment: &str) -> String {
    // Deterministic identity shared with the Rust sandbox service so an
    // existing workspace directory keeps the same sandbox ID.
    let digest = Sha256::digest(format!("peri-sandbox-session:{environment}"));
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sbx_{hex}")
}

#[derive(Deserialize)]
struct View {
    sandbox_id: String,
    state: String,
    has_started: bool,
    mcp_url: Option<String>,
    #[serde(skip)]
    workspace_path: PathBuf,
}

impl View {
    fn state(&self) -> SandboxBridgeState {
        if self.state == "stopped" && !self.has_started {
            return SandboxBridgeState::Reserved;
        }
        SandboxBridgeState::parse(Some(&self.state))
    }
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    size_bytes: u64,
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Entry>,
    next_cursor: Option<String>,
}

pub(super) fn read_problem(bytes: &[u8]) -> (String, String) {
    let value: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
    let code = value["type"]
        .as_str()
        .and_then(|value| value.strip_prefix("urn:peri:sandbox:problem:"))
        .unwrap_or("unknown");
    let detail = value["detail"]
        .as_str()
        .unwrap_or("sandbox bridge rejected the request");
    (code.to_owned(), detail.to_owned())
}

impl SandboxClient {
    pub(super) fn native_url(&self, id: &str, suffix: &str) -> Result<Url, SandboxClientError> {
        if !is_sandbox_id(id) {
            return Err(SandboxClientError::Invalid(
                "invalid native sandbox_id".to_owned(),
            ));
        }
        Url::parse(&format!(
            "{}/v1/sandboxes/{id}{suffix}",
            self.config.base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|error| SandboxClientError::Invalid(error.to_string()))
    }

    async fn native_view(
        &self,
        request: reqwest::RequestBuilder,
        id: &str,
    ) -> Result<View, SandboxClientError> {
        Self::read_native_view(self.send(request, true).await?, id).await
    }

    async fn read_native_view(
        response: reqwest::Response,
        id: &str,
    ) -> Result<View, SandboxClientError> {
        let invalid_path = || {
            SandboxClientError::Invalid(
                "native sandbox did not confirm its workspace path".to_owned(),
            )
        };
        let path = response
            .headers()
            .get("x-peri-sandbox-workspace")
            .ok_or_else(invalid_path)?;
        let path = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(path.as_bytes())
            .map_err(|_| invalid_path())?;
        let path = String::from_utf8(path).map_err(|_| invalid_path())?;
        // The sandbox service is Unix-only, so the header always carries a
        // POSIX path. Validate it with POSIX rules instead of host path
        // semantics; a Windows gateway must accept a Linux workspace path.
        if !crate::vaults::session::is_absolute_workspace(&path) {
            return Err(invalid_path());
        }
        let path = PathBuf::from(path);
        if path.file_name().and_then(std::ffi::OsStr::to_str) != Some("workspace")
            || path
                .parent()
                .and_then(std::path::Path::file_name)
                .and_then(std::ffi::OsStr::to_str)
                != Some(id)
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(invalid_path());
        }
        let bytes = response
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        let mut view: View = serde_json::from_slice(&bytes)
            .map_err(|e| SandboxClientError::Invalid(e.to_string()))?;
        if view.sandbox_id != id {
            return Err(SandboxClientError::Invalid(
                "native sandbox response has a different ID".to_owned(),
            ));
        }
        view.workspace_path = path;
        Ok(view)
    }

    fn native_binding(
        &self,
        environment: &str,
        view: &View,
    ) -> Result<SandboxMcpBinding, SandboxClientError> {
        let url = self.native_url(&view.sandbox_id, "/mcp")?.to_string();
        if view.mcp_url.as_ref().is_some_and(|actual| actual != &url) {
            return Err(SandboxClientError::Invalid(
                "sandbox MCP URL differs from the trusted bridge URL".to_owned(),
            ));
        }
        Ok(SandboxMcpBinding {
            logical_env_id: environment.to_owned(),
            sandbox_id: view.sandbox_id.clone(),
            workspace_path: view.workspace_path.clone(),
            mcp_url: url,
            token: self.config.token.clone(),
        })
    }

    pub(super) async fn native_reserve(
        &self,
        environment: &str,
    ) -> Result<SandboxReservation, SandboxClientError> {
        if !is_valid_logical_env_id(environment) || environment.starts_with("env_vlt_") {
            return Err(SandboxClientError::Invalid(
                "invalid ordinary environment ID".to_owned(),
            ));
        }
        let id = sandbox_id(environment);
        let request = self
            .http
            .put(self.native_url(&id, "")?)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(r#"{"profile":"default","source":"peri-swarm"}"#);
        let view = self.native_view(request, &id).await?;
        Ok(SandboxReservation {
            binding: self.native_binding(environment, &view)?,
            run_id: None,
            last_used_at: None,
            state: view.state(),
        })
    }

    pub(crate) async fn start_native(
        &self,
        environment: &str,
        id: &str,
    ) -> Result<SandboxMcpBinding, SandboxClientError> {
        let timeout = Duration::from_secs(60);
        let response = self
            .send(
                self.http
                    .post(self.native_url(id, "/start")?)
                    .timeout(timeout),
                true,
            )
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        if response.status() == reqwest::StatusCode::ACCEPTED {
            loop {
                let view = self
                    .native_view(self.http.get(self.native_url(id, "")?), id)
                    .await?;
                if view.state() == SandboxBridgeState::Ready {
                    return self.native_binding(environment, &view);
                }
                if view.state() != SandboxBridgeState::Starting
                    || tokio::time::Instant::now() >= deadline
                {
                    return Err(SandboxClientError::Invalid(
                        "sandbox did not become ready".to_owned(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let view = Self::read_native_view(response, id).await?;
        if view.state() != SandboxBridgeState::Ready || view.mcp_url.is_none() {
            return Err(SandboxClientError::Invalid(
                "sandbox start did not confirm readiness".to_owned(),
            ));
        }
        self.native_binding(environment, &view)
    }

    pub(super) async fn native_stop(&self, id: &str) -> Result<(), SandboxClientError> {
        let deadline = tokio::time::Instant::now() + RESERVE_TIMEOUT;
        loop {
            let response = self
                .send(
                    self.http
                        .post(self.native_url(id, "/stop")?)
                        .timeout(Duration::from_secs(25)),
                    true,
                )
                .await?;
            match response.status() {
                reqwest::StatusCode::NO_CONTENT => return Ok(()),
                reqwest::StatusCode::ACCEPTED if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                _ => {
                    return Err(SandboxClientError::Invalid(
                        "sandbox stop is unconfirmed".to_owned(),
                    ));
                }
            }
        }
    }

    pub(super) async fn native_observe(
        &self,
        environment: &str,
        id: &str,
    ) -> Result<SandboxObservation, SandboxClientError> {
        let view = self
            .native_view(self.http.get(self.native_url(id, "")?), id)
            .await?;
        Ok(SandboxObservation {
            logical_env_id: environment.to_owned(),
            state: view.state(),
            sandbox_id: view.sandbox_id,
            run_id: None,
            workspace_path: view.workspace_path,
            last_error: None,
        })
    }

    pub(super) async fn native_write_file(
        &self,
        environment: &str,
        path: &str,
        data: &str,
    ) -> Result<SandboxFileEntry, SandboxClientError> {
        let relative = path.strip_prefix("/workspace/").ok_or_else(|| {
            SandboxClientError::Invalid("file must be under /workspace".to_owned())
        })?;
        let mut url = self.native_url(&sandbox_id(environment), "/file")?;
        url.query_pairs_mut().append_pair("path", relative);
        let data = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| SandboxClientError::Invalid(e.to_string()))?;
        let request = self
            .http
            .put(url)
            .timeout(FILE_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(data);
        let bytes = self
            .send(request, true)
            .await?
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        let entry: Entry = serde_json::from_slice(&bytes)
            .map_err(|e| SandboxClientError::Invalid(e.to_string()))?;
        if entry.path != relative {
            return Err(SandboxClientError::Invalid(
                "sandbox wrote a different file".to_owned(),
            ));
        }
        Ok(SandboxFileEntry {
            path: path.to_owned(),
            size_bytes: entry.size_bytes,
        })
    }

    pub(super) async fn native_list_files(
        &self,
        environment: &str,
        window: &EnvironmentFilesWindow,
    ) -> Result<SandboxFilePage, SandboxClientError> {
        let prefix = match window.path.as_deref() {
            None | Some("/workspace") => "",
            Some(path) => path.strip_prefix("/workspace/").ok_or_else(|| {
                SandboxClientError::Invalid("directory must be under /workspace".to_owned())
            })?,
        };
        let mut url = self.native_url(&sandbox_id(environment), "/files")?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("prefix", prefix)
                .append_pair("limit", &window.limit.to_string())
                .append_pair("order", window.order.as_str());
            if let Some(cursor) = &window.page {
                query.append_pair("cursor", cursor);
            }
        }
        let bytes = self
            .send(self.http.get(url).timeout(FILE_TIMEOUT), true)
            .await?
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        let page: Page = serde_json::from_slice(&bytes)
            .map_err(|e| SandboxClientError::Invalid(e.to_string()))?;
        Ok(SandboxFilePage {
            data: page
                .items
                .into_iter()
                .map(|file| SandboxFileEntry {
                    path: format!("{OFFICIAL_WORKSPACE_ROOT}/{}", file.path),
                    size_bytes: file.size_bytes,
                })
                .collect(),
            has_more: page.next_cursor.is_some(),
            next: page.next_cursor,
        })
    }
}
