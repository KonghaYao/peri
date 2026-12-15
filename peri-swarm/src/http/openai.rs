//! OpenAI-compatible surface for external callers (opt-in).
//!
//! Two routes only: `POST /v1/chat/completions` and `GET /v1/models`. Callers
//! name a **profile alias**; the trusted settings document maps each alias to
//! the internal gateway route (`config.profiles[alias].model`). Aliases come
//! from the same typed `Profiles` model the ACP provider resolver uses, so an
//! unknown `profiles.*` key is never advertised here. Before a chat request
//! leaves the process its `model` is rewritten to that route, the caller's
//! `Authorization` is dropped and the gateway client key is used instead, so
//! neither route names nor the upstream key are client-visible.
//!
//! The response body is handed to axum as a stream: no total timeout, no
//! buffering and no background task. When the client disconnects the body is
//! dropped, which cancels the upstream request.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::State;
use axum::http::header::{ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::error::from_bytes_rejection;
use super::AppState;
use crate::config::{parse_env_switch, ConfigError, SETTINGS_JSON_ENV, SETTINGS_PATH_ENV};
use crate::domain::{ErrorCode, ErrorKind, SwarmError};

/// Opt-in switch for the two OpenAI-compatible routes. Default off; a value
/// outside the shared switch vocabulary fails the start instead of guessing.
pub const OPENAI_PASSTHROUGH_ENV: &str = "PERI_SWARM_OPENAI_PASSTHROUGH";

/// `/v1/models` deliberately reports a deployment constant, never a provider
/// id or an upstream model name.
const MODEL_OWNER: &str = "peri-swarm";
const GATEWAY_OPERATION: &str = "llm_gateway";
/// The gateway is internal; only connection establishment has a deadline. A
/// streamed completion may legitimately take as long as the model needs.
const GATEWAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CHAT_COMPLETIONS_PATH: &str = "/chat/completions";

#[derive(Deserialize)]
struct SettingsDocument {
    config: Option<SettingsConfigDocument>,
}

#[derive(Deserialize)]
struct SettingsConfigDocument {
    #[serde(default)]
    providers: Vec<ProviderDocument>,
}

#[derive(Deserialize)]
struct ProviderDocument {
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(rename = "apiKey", default)]
    api_key: String,
    #[serde(rename = "baseUrl", default)]
    base_url: String,
}

/// Resolved passthrough configuration: one gateway, one client key and the
/// alias → route map. Constructed at startup so an incomplete document fails
/// the process rather than a request.
#[derive(Clone)]
pub struct OpenAiPassthrough {
    client: reqwest::Client,
    client_authorization: HeaderValue,
    gateway_url: String,
    routes: BTreeMap<String, String>,
}

impl std::fmt::Debug for OpenAiPassthrough {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiPassthrough")
            .field("aliases", &self.routes.len())
            .field("client_key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl OpenAiPassthrough {
    /// Resolve the passthrough from the process environment (or an equivalent
    /// lookup). `Ok(None)` means the opt-in is off.
    ///
    /// When enabled, `PERI_SWARM_SETTINGS_PATH` wins over
    /// `PERI_SWARM_SETTINGS_JSON`; an unreadable path is an error, not a
    /// fallback. Having neither source is also an error.
    pub fn from_env_map<F>(lookup: F) -> Result<Option<Self>, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        if !parse_env_switch(&lookup, OPENAI_PASSTHROUGH_ENV)? {
            return Ok(None);
        }
        let (document, variable) = match lookup(SETTINGS_PATH_ENV) {
            Some(path) => {
                if path.trim().is_empty() {
                    return Err(ConfigError::invalid(SETTINGS_PATH_ENV, "must not be empty"));
                }
                let document = std::fs::read_to_string(&path).map_err(|error| {
                    ConfigError::invalid(
                        SETTINGS_PATH_ENV,
                        format!("cannot read the settings document: {error}"),
                    )
                })?;
                (document, SETTINGS_PATH_ENV)
            }
            None => match lookup(SETTINGS_JSON_ENV) {
                Some(document) => (document, SETTINGS_JSON_ENV),
                None => {
                    return Err(ConfigError::invalid(
                        OPENAI_PASSTHROUGH_ENV,
                        format!("requires {SETTINGS_PATH_ENV} or {SETTINGS_JSON_ENV}"),
                    ));
                }
            },
        };
        Self::from_settings_document(&document, variable).map(Some)
    }

    /// Parse the trusted settings document. `variable` names the source so the
    /// error points the operator at the file or the JSON variable.
    pub fn from_settings_document(
        document: &str,
        variable: &'static str,
    ) -> Result<Self, ConfigError> {
        let parsed: SettingsDocument = serde_json::from_str(document).map_err(|error| {
            ConfigError::invalid(
                variable,
                format!("expected a settings JSON document: {error}"),
            )
        })?;
        let config = parsed
            .config
            .ok_or_else(|| ConfigError::invalid(variable, "missing config object"))?;
        // Profile slots come from the same typed model the ACP resolver uses.
        // Unknown `profiles.*` keys are ignored there; here they are warned about
        // and filtered out, so this route never advertises an alias that
        // managed-agent create cannot resolve.
        let profiles = crate::config::parse_settings_profiles(document)
            .map_err(|reason| ConfigError::invalid(variable, reason))?;
        if !profiles.unknown_slots.is_empty() {
            tracing::warn!(
                ignored_slots = %profiles.unknown_slots.join(", "),
                valid_slots = %profiles.valid_slots().join(", "),
                "config.profiles: unknown profile slot ignored by the OpenAI passthrough"
            );
        }
        if profiles.bindings.is_empty() {
            let reason = if profiles.unknown_slots.is_empty() {
                "config.profiles must define at least one alias".to_owned()
            } else {
                format!(
                    "config.profiles must define at least one alias; ignored unknown slot(s): {}; valid slots: {}",
                    profiles.unknown_slots.join(", "),
                    profiles.valid_slots().join(", ")
                )
            };
            return Err(ConfigError::invalid(variable, reason));
        }

        let mut providers: BTreeMap<String, ProviderDocument> = BTreeMap::new();
        for provider in config.providers {
            if provider.id.trim().is_empty() {
                return Err(ConfigError::invalid(
                    variable,
                    "every provider must have a non-empty id",
                ));
            }
            if providers.insert(provider.id.clone(), provider).is_some() {
                return Err(ConfigError::invalid(
                    variable,
                    "provider ids must be unique",
                ));
            }
        }

        // Every profile must resolve through one provider: one gateway, one
        // client key. Two providers would need a routing policy this route
        // deliberately does not have.
        let mut referenced: Option<&str> = None;
        for binding in &profiles.bindings {
            if binding.provider.trim().is_empty() {
                return Err(ConfigError::invalid(
                    variable,
                    format!("profile `{}` must name a provider", binding.alias),
                ));
            }
            if binding.model.trim().is_empty() {
                return Err(ConfigError::invalid(
                    variable,
                    format!("profile `{}` must name a model", binding.alias),
                ));
            }
            if let Some(first) = referenced {
                if first != binding.provider {
                    return Err(ConfigError::invalid(
                        variable,
                        "all profiles must reference the same provider",
                    ));
                }
            } else {
                referenced = Some(binding.provider.as_str());
            }
        }
        let Some(provider_id) = referenced else {
            return Err(ConfigError::invalid(
                variable,
                "config.profiles must define at least one alias",
            ));
        };
        let provider_id = provider_id.to_owned();
        let provider = providers.get(&provider_id).ok_or_else(|| {
            ConfigError::invalid(
                variable,
                format!("profile references unknown provider `{provider_id}`"),
            )
        })?;
        if provider.kind != "openai" {
            return Err(ConfigError::invalid(
                variable,
                format!("provider `{provider_id}` must have type `openai`"),
            ));
        }
        if provider.api_key.trim().is_empty() {
            return Err(ConfigError::invalid(
                variable,
                format!("provider `{provider_id}` must have a non-empty apiKey"),
            ));
        }
        if provider.base_url.trim().is_empty() {
            return Err(ConfigError::invalid(
                variable,
                format!("provider `{provider_id}` must have a non-empty baseUrl"),
            ));
        }
        if let Some(active) = profiles.active_alias.as_deref() {
            if !profiles
                .bindings
                .iter()
                .any(|binding| binding.alias == active)
            {
                return Err(ConfigError::invalid(
                    variable,
                    format!(
                        "config.active_alias must name a configured profile slot ({})",
                        profiles.valid_slots().join(", ")
                    ),
                ));
            }
        }

        let gateway_url = chat_completions_url(&provider.base_url, variable)?;
        // Upstream provider credentials have their own format. Never apply
        // the inbound deployment key policy to a local model provider.
        let mut client_authorization =
            HeaderValue::from_str(&format!("Bearer {}", provider.api_key)).map_err(|_| {
                ConfigError::invalid(variable, "provider apiKey is not a valid header value")
            })?;
        client_authorization.set_sensitive(true);
        let client = reqwest::Client::builder()
            .connect_timeout(GATEWAY_CONNECT_TIMEOUT)
            // The gateway is an internal deployment address. An environment or
            // system proxy must never sit between this process and it.
            .no_proxy()
            // A redirect is a gateway misconfiguration, not a client-visible
            // response; following one would also turn the POST into a GET.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ConfigError::invalid(variable, "could not build the gateway client"))?;
        let routes = profiles
            .bindings
            .into_iter()
            .map(|binding| (binding.alias.to_owned(), binding.model))
            .collect();

        Ok(Self {
            client,
            client_authorization,
            gateway_url,
            routes,
        })
    }

    /// Configured aliases, in stable order. These are the only model ids this
    /// gateway advertises.
    pub fn aliases(&self) -> impl Iterator<Item = &str> {
        self.routes.keys().map(String::as_str)
    }

    #[must_use]
    fn gateway_url(&self) -> &str {
        &self.gateway_url
    }

    /// Validate the caller's JSON and replace `model` (an alias) with the
    /// gateway route. The rest of the document is forwarded unchanged.
    fn rewrite_request(&self, body: &[u8]) -> Result<Vec<u8>, SwarmError> {
        let mut value: Value = serde_json::from_slice(body)
            .map_err(|_| SwarmError::invalid_input("request body must be a JSON object"))?;
        let Some(object) = value.as_object_mut() else {
            return Err(SwarmError::invalid_input(
                "request body must be a JSON object",
            ));
        };
        let alias = object
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                SwarmError::invalid_input("request body must include a string `model`")
            })?;
        if alias.is_empty() {
            return Err(SwarmError::invalid_input("`model` must not be empty"));
        }
        let route = self
            .routes
            .get(&alias)
            .ok_or_else(|| SwarmError::model_not_found(&alias))?
            .clone();
        object.insert("model".to_owned(), Value::String(route));
        serde_json::to_vec(&value)
            .map_err(|_| SwarmError::invalid_input("request body could not be serialized"))
    }
}

/// `GET /v1/models`: the configured profile aliases in the OpenAI list shape.
#[utoipa::path(
    get,
    path = "/v1/models",
    operation_id = "listModels",
    tag = "openai",
    description = "Opt-in OpenAI-compatible passthrough (PERI_SWARM_OPENAI_PASSTHROUGH). When disabled this route still runs the auth/beta guard and answers 404 `passthrough_disabled`.",
    responses(
        (status = 200, description = "Configured profile aliases in the OpenAI list shape.", body = crate::http::openapi::OpenAiModelListResponse),
        (status = 400, description = "`unsupported_beta`; optional `OpenAI-Beta` header must be `agents=v1` when present.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`passthrough_disabled` when PERI_SWARM_OPENAI_PASSTHROUGH is off.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_models(State(state): State<AppState>) -> Result<Json<Value>, SwarmError> {
    let passthrough = state
        .openai_passthrough()
        .ok_or_else(SwarmError::passthrough_disabled)?;
    let data = passthrough
        .aliases()
        .map(|alias| {
            serde_json::json!({
                "id": alias,
                "object": "model",
                "created": 0u64,
                "owned_by": MODEL_OWNER,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({ "object": "list", "data": data })))
}

/// `POST /v1/chat/completions`: rewrite the model alias, call the internal
/// gateway and stream its response back without buffering.
#[utoipa::path(
    post,
    path = "/v1/chat/completions",
    operation_id = "createChatCompletion",
    tag = "openai",
    description = "Opt-in OpenAI-compatible passthrough. Validates a JSON object with a configured profile alias in `model`, rewrites it to the internal route, drops the caller Authorization, and relays the upstream 2xx response body as a stream without buffering. Failure bodies from the gateway are withheld and mapped to the Swarm error envelope.",
    params(
        ("Accept" = Option<String>, Header, description = "Forwarded to the upstream gateway; defaults to `application/json`.")
    ),
    request_body(
        content = crate::http::openapi::ChatCompletionsRequest,
        description = "OpenAI chat completions body; `model` must name a configured profile alias, other fields are forwarded unchanged. Parsed from raw JSON bytes, so the request `Content-Type` header is not checked."
    ),
    responses(
        (status = 200, description = "Upstream 2xx response relayed as-is (status mirrors upstream, usually 200). Response headers forwarded: `content-type`, `cache-control`, `retry-after`, `x-request-id`.", content(
            (crate::http::openapi::ChatCompletionResponse = "application/json"),
            (String = "text/event-stream")
        )),
        (status = 400, description = "`invalid_input`, `invalid_request`, `unsupported_beta`, or a gateway request-shape rejection.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`passthrough_disabled` when the passthrough is off, or `model_not_found` for an unknown alias.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large` when the request body exceeds 8 MiB, or `invalid_input` when the upstream rejected it as too large.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`invalid_input`; the upstream model gateway rejected the request with 422 (body withheld).", body = crate::http::openapi::ErrorEnvelope),
        (status = 429, description = "`rate_limited`; upstream throttling with `Retry-After` preserved.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable` (`operation: llm_gateway`) on connection failure or other upstream errors.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let passthrough = state
        .openai_passthrough()
        .ok_or_else(SwarmError::passthrough_disabled)?;
    let body = body.map_err(from_bytes_rejection)?;
    let payload = passthrough.rewrite_request(&body)?;
    // The caller's Authorization is intentionally not forwarded; only the
    // content type we send and the response shape the caller accepts are.
    let accept = headers
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json");
    let request = passthrough
        .client
        .post(passthrough.gateway_url())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, accept)
        .header(AUTHORIZATION, passthrough.client_authorization.clone())
        .body(payload);
    let upstream = request.send().await.map_err(|error| {
        tracing::warn!(error = %error, "llm gateway request failed");
        SwarmError::upstream_unavailable(GATEWAY_OPERATION)
    })?;
    Ok(forward_response(upstream))
}

/// Rebuild the client response from the upstream one.
///
/// Only a 2xx body is relayed (as a stream). A failed gateway response may name
/// the provider, its internal address or the upstream model, so its body is
/// withheld: 429 keeps its status and `Retry-After` for backoff, request-shape
/// failures stay client errors, and everything else becomes `502`. The caller
/// never sees gateway or provider details.
fn forward_response(upstream: reqwest::Response) -> Response {
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let upstream_headers = upstream.headers().clone();
    if !status.is_success() {
        tracing::warn!(
            status = status.as_u16(),
            "llm gateway returned an error; its body was withheld"
        );
        return normalize_gateway_failure(status, &upstream_headers);
    }
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    for name in [
        CONTENT_TYPE,
        CACHE_CONTROL,
        RETRY_AFTER,
        HeaderName::from_static("x-request-id"),
    ] {
        if let Some(value) = upstream_headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

/// Map a failed gateway response onto the swarm error envelope without relaying
/// the upstream body.
fn normalize_gateway_failure(status: StatusCode, headers: &HeaderMap) -> Response {
    let error = match status {
        StatusCode::TOO_MANY_REQUESTS => SwarmError::rate_limited(),
        StatusCode::BAD_REQUEST
        | StatusCode::PAYLOAD_TOO_LARGE
        | StatusCode::UNPROCESSABLE_ENTITY => {
            let kind = match status {
                StatusCode::PAYLOAD_TOO_LARGE => ErrorKind::PayloadTooLarge,
                StatusCode::UNPROCESSABLE_ENTITY => ErrorKind::Unprocessable,
                _ => ErrorKind::BadRequest,
            };
            SwarmError::new(
                kind,
                ErrorCode::InvalidInput,
                "the model gateway rejected the request",
            )
        }
        _ => SwarmError::upstream_unavailable(GATEWAY_OPERATION),
    };
    let mut response = error.into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        if let Some(value) = headers.get(RETRY_AFTER) {
            response.headers_mut().insert(RETRY_AFTER, value.clone());
        }
    }
    response
}

/// `baseUrl` → `POST <baseUrl>/chat/completions`.
///
/// Plain `http` only: this build has no TLS client. A query or fragment would
/// silently change the endpoint, so both are rejected.
fn chat_completions_url(base_url: &str, variable: &'static str) -> Result<String, ConfigError> {
    let url = Url::parse(base_url.trim())
        .map_err(|_| ConfigError::invalid(variable, "provider baseUrl must be an absolute URL"))?;
    if url.scheme() != "http" {
        return Err(ConfigError::invalid(
            variable,
            "provider baseUrl must use http; this build has no TLS client",
        ));
    }
    if url.host_str().is_none() {
        return Err(ConfigError::invalid(
            variable,
            "provider baseUrl must include a host",
        ));
    }
    if url.query().is_some() {
        return Err(ConfigError::invalid(
            variable,
            "provider baseUrl must not carry a query string",
        ));
    }
    if url.fragment().is_some() {
        return Err(ConfigError::invalid(
            variable,
            "provider baseUrl must not carry a fragment",
        ));
    }
    Ok(format!(
        "{}{CHAT_COMPLETIONS_PATH}",
        url.as_str().trim_end_matches('/')
    ))
}
