//! 版本化 seed 协议与严格回执。没有旧 reserve 回退，也不读取错误响应体。

use std::path::{Component, Path};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{is_valid_logical_env_id, BunSandboxClient, SandboxClientError, SandboxMcpBinding};
use crate::domain::template_bundle::{is_sha256, TemplateBundle};
use crate::store::TEMPLATE_ENVIRONMENT_PREFIX;

const VERSION: u8 = 1;
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_REQUEST_BYTES: usize = 6 * 1024 * 1024;
const MAX_RECEIPT_BYTES: usize = 8 * 1024;

#[derive(Serialize)]
struct SeedFile<'a> {
    path: &'a str,
    data: String,
}

#[derive(Serialize)]
#[serde(
    tag = "mode",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum SeedRequest<'a> {
    Create {
        version: u8,
        seed_sha256: &'a str,
        file_count: usize,
        total_bytes: u64,
        files: Vec<SeedFile<'a>>,
    },
    Attach {
        version: u8,
        seed_sha256: &'a str,
        sandbox_id: &'a str,
    },
    Abort {
        version: u8,
        seed_sha256: &'a str,
        sandbox_id: &'a str,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    version: u8,
    logical_env_id: String,
    sandbox_id: String,
    workspace_path: String,
    seed_sha256: String,
    file_count: usize,
    total_bytes: u64,
}

pub(crate) enum SeededReservation<'a> {
    Create {
        files: &'a TemplateBundle,
    },
    Attach {
        sandbox_id: &'a str,
        workspace_path: &'a str,
        file_count: usize,
        total_bytes: u64,
    },
    Abort {
        sandbox_id: &'a str,
    },
}

fn invalid() -> SandboxClientError {
    SandboxClientError::Invalid("invalid seed receipt or request".into())
}

fn transport() -> SandboxClientError {
    SandboxClientError::Unavailable("seed bridge transport failed".into())
}

fn derive_sandbox_id(id: &str) -> String {
    let digest = Sha256::digest(format!("peri-sandbox-session:{id}"));
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sbx_{hex}")
}

/// The bridge reports the path it actually created, so receipts are host
/// native. POSIX receipts remain byte-strict: no backslashes, no empty or
/// `.`/`..` segments.
#[cfg(unix)]
fn valid_workspace(path: &str, sandbox_id: &str) -> bool {
    let normalized = Path::new(path);
    normalized.is_absolute()
        && !path.contains(['\\', '\0'])
        && !path[1..]
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        && normalized.ends_with(Path::new(sandbox_id).join("workspace"))
        && normalized
            .ancestors()
            .nth(2)
            .is_some_and(|root| root.components().any(|c| matches!(c, Component::Normal(_))))
}

/// Windows receipts may be drive, UNC or `\\?\` verbatim paths. `components()`
/// normalizes `.` and repeated separators away, so the raw string is checked
/// first; drive-relative forms and any `..` are still rejected.
#[cfg(windows)]
fn valid_workspace(path: &str, sandbox_id: &str) -> bool {
    let normalized = Path::new(path);
    normalized.is_absolute()
        && !path.contains('\0')
        && !has_empty_or_dot_segment(path)
        && !normalized
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        && normalized.ends_with(Path::new(sandbox_id).join("workspace"))
        && normalized
            .ancestors()
            .nth(2)
            .is_some_and(|root| root.components().any(|c| matches!(c, Component::Normal(_))))
}

#[cfg(windows)]
fn has_empty_or_dot_segment(path: &str) -> bool {
    let mut started = false;
    for part in path.split(['\\', '/']) {
        if part.is_empty() {
            // The `\\` and `\\?\` prefixes start with consecutive separators.
            if started {
                return true;
            }
            continue;
        }
        if matches!(part, "." | "..") {
            return true;
        }
        started = true;
    }
    false
}

impl BunSandboxClient {
    pub(crate) async fn seeded_reservation(
        &self,
        id: &str,
        seed_sha256: &str,
        mode: SeededReservation<'_>,
    ) -> Result<Option<SandboxMcpBinding>, SandboxClientError> {
        if !id.starts_with(TEMPLATE_ENVIRONMENT_PREFIX)
            || !is_valid_logical_env_id(id)
            || !is_sha256(seed_sha256)
        {
            return Err(invalid());
        }
        let sandbox = derive_sandbox_id(id);
        let (wire, expected) = match mode {
            SeededReservation::Create { files } => {
                let file_count = files.files().len();
                let total_bytes = files
                    .files()
                    .iter()
                    .map(|file| file.data().len() as u64)
                    .sum();
                let files = files
                    .files()
                    .iter()
                    .map(|file| SeedFile {
                        path: file.path(),
                        data: STANDARD.encode(file.data()),
                    })
                    .collect();
                (
                    SeedRequest::Create {
                        version: VERSION,
                        seed_sha256,
                        file_count,
                        total_bytes,
                        files,
                    },
                    Some((None, file_count, total_bytes)),
                )
            }
            SeededReservation::Attach {
                sandbox_id,
                workspace_path,
                file_count,
                total_bytes,
            } if sandbox_id == sandbox => (
                SeedRequest::Attach {
                    version: VERSION,
                    seed_sha256,
                    sandbox_id,
                },
                Some((Some(workspace_path), file_count, total_bytes)),
            ),
            SeededReservation::Abort { sandbox_id } if sandbox_id == sandbox => (
                SeedRequest::Abort {
                    version: VERSION,
                    seed_sha256,
                    sandbox_id,
                },
                None,
            ),
            _ => return Err(invalid()),
        };
        let retry_create = matches!(wire, SeedRequest::Create { .. });
        let body = serde_json::to_vec(&wire).map_err(|_| invalid())?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(invalid());
        }
        let mut url = self.environment_url(id)?;
        url.set_path(&format!("{}/seed", url.path()));
        let http = self.seed_http.as_ref().ok_or_else(transport)?;
        let token = self.config.token.as_deref().ok_or_else(transport)?;
        let request = |body: Vec<u8>| {
            http.post(url.clone())
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
        };
        let receipt = peri_time::timeout(TIMEOUT, async {
            let first = send(request(body.clone()), expected.is_none()).await;
            if retry_create && matches!(first, Err(SandboxClientError::Unavailable(_))) {
                return send(request(body), false).await;
            }
            first
        })
        .await
        .map_err(|_| transport())??;
        let Some((workspace_path, count, bytes)) = expected else {
            return Ok(None);
        };
        let receipt = receipt.ok_or_else(invalid)?;
        if receipt.version != VERSION
            || receipt.logical_env_id != id
            || receipt.sandbox_id != sandbox
            || receipt.seed_sha256 != seed_sha256
            || receipt.file_count != count
            || receipt.total_bytes != bytes
            || !valid_workspace(&receipt.workspace_path, &sandbox)
            || workspace_path.is_some_and(|path| receipt.workspace_path != path)
        {
            return Err(invalid());
        }
        Ok(Some(SandboxMcpBinding {
            logical_env_id: id.to_owned(),
            sandbox_id: sandbox,
            workspace_path: receipt.workspace_path.into(),
            mcp_url: format!(
                "{}/sandboxes/{id}/mcp",
                self.config.base_url.as_str().trim_end_matches('/')
            ),
            token: self.config.token.clone(),
        }))
    }
}

async fn send(
    request: reqwest::RequestBuilder,
    abort: bool,
) -> Result<Option<Receipt>, SandboxClientError> {
    let mut response = request.send().await.map_err(|_| transport())?;
    let status = response.status();
    if abort && status == reqwest::StatusCode::NO_CONTENT {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(SandboxClientError::Rejected {
            status: status.as_u16(),
            code: "seed_rejected".into(),
            message: "seed bridge rejected the operation".into(),
        });
    }
    if abort || status != reqwest::StatusCode::OK {
        return Err(invalid());
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| transport())? {
        if chunk.len() > MAX_RECEIPT_BYTES - data.len() {
            return Err(invalid());
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(|_| invalid())
}

#[cfg(test)]
#[path = "seed_test.rs"]
mod tests;
