//! OpenSandbox execd foreground /command subset. The endpoint is provisioned
//! by the operator. Do not follow redirects or replay an interrupted command.
use super::{location, ExecEvent, ExecutionTarget, Sender, START_TIMEOUT};
use anyhow::{bail, ensure, Context, Result};
use reqwest::header::{HeaderValue, ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::Duration;
use url::{Host, Url};

pub(super) struct Execd {
    pub(super) identity: String,
    endpoint: Url,
    token: Option<HeaderValue>,
    client: reqwest::Client,
}

impl Execd {
    pub(super) fn new(target: &ExecutionTarget) -> Result<Self> {
        ensure!(
            target.protocol.as_deref() == Some("opensandbox-execd"),
            "unsupported workspace HTTP protocol"
        );
        let base = target
            .base_url
            .as_ref()
            .context("HTTP target requires baseUrl")?;
        let mut endpoint = Url::parse(base).context("invalid workspace baseUrl")?;
        let loopback = match endpoint.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain("localhost")) => true,
            _ => false,
        };
        ensure!(
            endpoint.has_host()
                && (endpoint.scheme() == "https" || (endpoint.scheme() == "http" && loopback))
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "workspace HTTP requires HTTPS or loopback HTTP, without userinfo, query or fragment"
        );
        endpoint
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid HTTP target path"))?
            .pop_if_empty()
            .push("command");
        let token = target
            .credential_ref
            .as_deref()
            .map(|name| -> Result<_> {
                ensure!(
                    !name.is_empty()
                        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                    "invalid execd credential reference"
                );
                // VarError::NotUnicode retains the raw environment value. Never
                // put the credential in a diagnostic, including nested causes.
                let value = std::env::var(name)
                    .map_err(|_| anyhow::anyhow!("missing or invalid execd access token"))?;
                ensure!(!value.trim().is_empty(), "empty execd access token");
                let mut token =
                    HeaderValue::from_str(&value).context("invalid execd access token")?;
                token.set_sensitive(true);
                Ok(token)
            })
            .transpose()?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .build()?;
        let key = format!("execd-v1\0{endpoint}\0{:?}", target.credential_ref);
        Ok(Self {
            identity: super::identity("execd", &Sha256::digest(key.as_bytes())),
            endpoint,
            token,
            client,
        })
    }

    pub(super) async fn execute(
        &self,
        script: &str,
        tx: &Sender,
        timeout: Option<Duration>,
    ) -> Result<i32> {
        // execd expands $ and ~ in its cwd field. Locate literal directories
        // inside Bash instead. Don't allow /bin/sh to interpret our script.
        let command = format!(
            "exec bash --noprofile --norc -p -c {}",
            location::quote(script)
        );
        ensure!(
            command.len() <= 120 * 1024,
            "execd command exceeds safe argv size"
        );
        let mut body = json!({"command": command, "cwd": "/", "background": false});
        if let Some(duration) = timeout {
            let millis =
                i64::try_from(duration.as_millis().max(1)).context("execd timeout overflow")?;
            body["timeout"] = json!(millis);
        }
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(ACCEPT, "text/event-stream")
            .json(&body);
        if let Some(token) = &self.token {
            request = request.header("X-EXECD-ACCESS-TOKEN", token.clone());
        }
        let mut response = peri_time::timeout(START_TIMEOUT, request.send())
            .await
            .context("execd command start timed out; remote status unknown")??;
        ensure!(
            response.status() == reqwest::StatusCode::OK,
            "execd returned HTTP {}",
            response.status()
        );
        let mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or("")
            .trim();
        ensure!(
            mime.eq_ignore_ascii_case("text/event-stream"),
            "invalid execd response content type"
        );
        let mut decoder = Decoder::default();
        loop {
            let next = if decoder.exit.is_some() {
                peri_time::timeout(Duration::from_secs(3), response.chunk())
                    .await
                    .context("execd response did not close after terminal frame")?
            } else {
                response.chunk().await
            }
            .context("execd response interrupted; remote status unknown")?;
            let Some(chunk) = next else {
                return decoder.finish();
            };
            decoder.feed(&chunk, tx).await?;
        }
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
    exit_code: Option<i32>,
    error: Option<CommandError>,
}

#[derive(Deserialize)]
struct CommandError {
    ename: String,
    evalue: Option<String>,
    exit_code: Option<i32>,
}

#[derive(Default)]
struct Decoder {
    pending: Vec<u8>,
    exit: Option<i32>,
    started: bool,
}

impl Decoder {
    async fn feed(&mut self, chunk: &[u8], tx: &Sender) -> Result<()> {
        // Both legacy JSON and SSE use blank-line frame separators. Delimit
        // before UTF-8 decoding so network splits can occur inside a character.
        for &byte in chunk {
            ensure!(
                self.pending.len() < 1024 * 1024,
                "execd frame exceeds 1 MiB"
            );
            self.pending.push(byte);
            if byte != b'\n'
                || !(self.pending.ends_with(b"\n\n") || self.pending.ends_with(b"\n\r\n"))
            {
                continue;
            }
            let raw = std::str::from_utf8(&self.pending)?
                .trim_start_matches('\u{feff}')
                .trim();
            let data = if raw.starts_with('{') {
                raw.to_owned()
            } else {
                let mut lines = Vec::new();
                for line in raw.lines() {
                    if let Some(s) = line.strip_prefix("data:") {
                        lines.push(s.trim_start());
                    } else {
                        ensure!(
                            line.starts_with(':')
                                || line.starts_with("id:")
                                || line.starts_with("event:")
                                || line.starts_with("retry:"),
                            "invalid execd event framing"
                        );
                    }
                }
                lines.join("\n")
            };
            self.pending.clear();
            if !data.is_empty() {
                self.frame(
                    serde_json::from_str(&data).context("invalid execd JSON event")?,
                    tx,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn frame(&mut self, frame: Frame, tx: &Sender) -> Result<()> {
        if frame.kind == "ping" || frame.kind == "status" {
            return Ok(());
        }
        ensure!(self.exit.is_none(), "execd sent data after terminal frame");
        match frame.kind.as_str() {
            "init" => {
                ensure!(!self.started, "duplicate execd init");
                self.started = true;
            }
            "stdout" | "stderr" => {
                let bytes = frame
                    .text
                    .context("missing execd output text")?
                    .into_bytes();
                let event = if frame.kind == "stdout" {
                    ExecEvent::Stdout(bytes)
                } else {
                    ExecEvent::Stderr(bytes)
                };
                tx.send(Ok(event))
                    .await
                    .context("workspace output consumer detached")?;
            }
            "execution_complete" => {
                ensure!(
                    frame.exit_code == Some(0) && frame.error.is_none(),
                    "execd success missing valid exit status"
                );
                self.exit = Some(0);
            }
            "error" => {
                let error = frame.error.context("execd missing error details")?;
                ensure!(frame.exit_code.is_none(), "ambiguous execd exit status");
                let detail = error.evalue.as_deref().unwrap_or("");
                match (error.ename.as_str(), error.exit_code) {
                    ("CommandTimeout", _) => bail!("execd command timed out: {detail}"),
                    ("CommandExecError", Some(code)) if code != 0 => self.exit = Some(code),
                    _ => bail!(
                        "execd {} without reliable exit status: {detail}",
                        error.ename
                    ),
                }
            }
            other => bail!("unexpected execd event {other}"),
        }
        Ok(())
    }

    fn finish(self) -> Result<i32> {
        ensure!(
            self.pending.iter().all(u8::is_ascii_whitespace),
            "truncated execd frame"
        );
        self.exit
            .context("execd stream ended without terminal status")
    }
}

#[cfg(test)]
#[path = "http_test.rs"]
mod tests;
