use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::error::VaultApiError;
use super::vaults::{is_vault_path, MAX_REQUEST_TARGET_BYTES};
use super::{AppState, CONTRACT_HEADER, CONTRACT_VERSION, EXPECT_HEADER, OPENAI_BETA_HEADER};
use crate::domain::SwarmError;

/// 门禁失败。旧 Agents 路由保持既有信封；Vault 路由使用带 `type`/`param` 的投影。
enum GateError {
    Swarm(SwarmError),
    Vault(VaultApiError),
}

impl From<SwarmError> for GateError {
    fn from(error: SwarmError) -> Self {
        Self::Swarm(error)
    }
}

impl From<VaultApiError> for GateError {
    fn from(error: VaultApiError) -> Self {
        Self::Vault(error)
    }
}

impl IntoResponse for GateError {
    fn into_response(self) -> Response {
        match self {
            Self::Swarm(error) => error.into_response(),
            Self::Vault(error) => error.into_response(),
        }
    }
}

/// Contract, deployment-key and Beta-header gate shared by every route.
///
/// Vault routes additionally require a single `OpenAI-Beta: agents=v1`, bound
/// their request target, and answer with the Vault error envelope plus
/// `Cache-Control: no-store`. Old Agents requests keep their previous behavior.
pub async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let vault = is_vault_path(request.uri().path());
    if let Err(error) = check_contract(&request, vault) {
        return finish(error.into_response(), vault);
    }
    if let Err(error) = check_auth(&state, &request, vault) {
        let mut response = error.into_response();
        if response.status() == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        return finish(response, vault);
    }
    if let Err(error) = check_beta(&request, vault) {
        return finish(error.into_response(), vault);
    }
    if vault {
        if let Err(error) = check_target(&request) {
            return finish(error.into_response(), vault);
        }
    }
    finish(next.run(request).await, vault)
}

fn finish(mut response: Response, vault: bool) -> Response {
    response
        .headers_mut()
        .insert(CONTRACT_HEADER, HeaderValue::from_static(CONTRACT_VERSION));
    if vault {
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

fn check_contract(request: &Request, vault: bool) -> Result<(), GateError> {
    let Some(value) = request.headers().get(EXPECT_HEADER) else {
        return Ok(());
    };
    if vault {
        // Vault 错误不引用收到的任何头值。
        return match value.to_str() {
            Ok(text) if text.trim() == CONTRACT_VERSION => Ok(()),
            _ => Err(VaultApiError::unsupported_contract().into()),
        };
    }
    let text = value
        .to_str()
        .map_err(|_| SwarmError::unsupported_contract("<non-ascii>"))?;
    if text.trim() == CONTRACT_VERSION {
        Ok(())
    } else {
        Err(SwarmError::unsupported_contract(text).into())
    }
}

fn check_auth(state: &AppState, request: &Request, vault: bool) -> Result<(), GateError> {
    if authorized(state, request) {
        return Ok(());
    }
    if vault {
        Err(VaultApiError::unauthorized().into())
    } else {
        Err(SwarmError::unauthorized().into())
    }
}

fn authorized(state: &AppState, request: &Request) -> bool {
    let Some(value) = request.headers().get(AUTHORIZATION) else {
        return false;
    };
    let Ok(text) = value.to_str() else {
        return false;
    };
    let Some((scheme, token)) = text.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer") && state.config().api_key.verify(token)
}

pub(crate) fn require_vault_beta(headers: &HeaderMap) -> Result<(), VaultApiError> {
    let mut values = headers.get_all(OPENAI_BETA_HEADER).iter();
    let single = values.next().filter(|_| values.next().is_none());
    match single.and_then(|value| value.to_str().ok()) {
        Some(text) if text.trim() == "agents=v1" => Ok(()),
        _ => Err(VaultApiError::unsupported_beta()),
    }
}

fn check_beta(request: &Request, vault: bool) -> Result<(), GateError> {
    if vault {
        return require_vault_beta(request.headers()).map_err(Into::into);
    }
    let Some(value) = request.headers().get(OPENAI_BETA_HEADER) else {
        return Ok(());
    };
    match value.to_str() {
        Ok(text) if text.trim() == "agents=v1" => Ok(()),
        _ => Err(SwarmError::unsupported_beta().into()),
    }
}

fn check_target(request: &Request) -> Result<(), VaultApiError> {
    let length = request
        .uri()
        .path_and_query()
        .map_or(0, |target| target.as_str().len());
    if length > MAX_REQUEST_TARGET_BYTES {
        Err(VaultApiError::query_too_large())
    } else {
        Ok(())
    }
}
