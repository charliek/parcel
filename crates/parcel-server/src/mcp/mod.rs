//! The MCP server at `<app origin>/mcp`: parcel's tools for agents (Claude,
//! Claude Code, …), on stridelabs-mcp.
//!
//! One credential reaches it. An MCP client signs in through the MCP provider
//! (slauth) and sends an access token minted for this resource (`aud` = the
//! resource URL), which works nowhere else in the app; the web session and
//! the REST API never accept one, and a command line's token for the REST API
//! is refused here, by its client as well as its audience.
//!
//! The token is verified and stripped before any tool runs, and each tool
//! resolves its caller to a parcel user and then calls the same functions as
//! the REST handlers, so access, limits and sharing rules are the API's own.

mod tools;

use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_LENGTH};
use axum::http::HeaderValue;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use stridelabs_auth::{bearer_token, JwksCache};
use stridelabs_mcp::{
    AuthMethod, McpAuthLayer, McpVerifier, Principal, ProtectedResource, ToolError,
};

use crate::auth::{self, AuthUser, AuthVia};
pub use crate::auth::{SCOPE_READ, SCOPE_WRITE};
use crate::error::AppError;
use crate::http::parcels::upload_permit;
use crate::state::AppState;

pub use tools::ParcelMcp;

/// The largest MCP request. rmcp reads and parses a whole request before a
/// tool runs, and a publish then decodes its files, so one request costs a
/// few times its size; far below the multipart upload limit, which the CLI
/// is for.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Requests bigger than this (or of unknown length) wait for an upload
/// permit before rmcp reads them, so concurrent publishes stay bounded by
/// `PARCEL_MAX_CONCURRENT_UPLOADS` as on the REST API; small ones don't.
const GATED_BODY_BYTES: u64 = 1024 * 1024;

fn max_body_bytes(state: &AppState) -> usize {
    usize::try_from(state.config.limits.max_upload_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(1024 * 1024)
        .min(MAX_BODY_BYTES)
}

/// Hold an upload permit for the life of a large request.
async fn upload_gate(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let length = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if length.is_some_and(|n| n <= GATED_BODY_BYTES) {
        return next.run(request).await;
    }
    match upload_permit(&state).await {
        Ok(_permit) => next.run(request).await,
        Err(e) => e.into_response(),
    }
}

/// What stands before the auth layer: it refuses a command line's token, and
/// one it can't read, and logs which ([`auth::bearer::mcp_refusal`]). Both
/// scopes are the same words here and on the API, so one that carried both
/// audiences would otherwise work at both.
async fn credential_gate(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let refused = bearer_token(&parts)
        .ok()
        .and_then(|raw| auth::bearer::mcp_refusal(raw, &state.config.providers));
    request = Request::from_parts(parts, body);
    if let Some(reason) = refused {
        tracing::info!(reason, "MCP credential refused");
        // No token at all is asked to sign in; one the auth layer can't read
        // gets its own answer to every token it refuses.
        let unreadable = HeaderValue::from_static("Bearer refused");
        request.headers_mut().insert(AUTHORIZATION, unreadable);
    }
    next.run(request).await
}

/// The MCP endpoint and its RFC 9728 metadata, to merge into the app router,
/// or `None` when the MCP server is off.
pub fn router(state: &AppState) -> Option<Router<AppState>> {
    let mcp = state.config.mcp.as_ref()?;
    let resource = ProtectedResource::new(
        &state.config.mcp_resource_url(),
        mcp.issuer.as_str(),
        [SCOPE_READ, SCOPE_WRITE],
    )
    .expect("config loading validated the MCP resource URL");

    // `McpVerifier::new`'s claim rules (nbf unchecked), over a key cache
    // that names parcel to the provider. Only access tokens (RFC 9068's
    // `typ: at+jwt`) are accepted: an ID token for this resource is refused
    // as a bearer token. slauth types them so from v2026.12.15 (its plan
    // 032), which this makes the oldest slauth parcel can work with.
    // A published key that can't verify is the provider's fault, as at the API
    // (`auth::bearer`): a 503, and the keys are asked for again.
    let keys = JwksCache::new(mcp.jwks_url.as_str(), state.http.clone())
        .with_app_name(&auth::APP_NAME)
        .report_unusable_keys(true);
    let provider = state
        .config
        .provider(&mcp.provider)
        .expect("config loading validated the MCP provider");
    let checks = resource.claim_checks().with_nbf_validation(false);
    let verifier = McpVerifier::with_cache(&resource, provider.with_signature_types(checks), keys)
        .expect("the resource's own claim checks match it")
        .with_access_token_type(true);
    let config = stridelabs_mcp::server_config(&resource, Vec::<String>::new())
        .with_max_request_body_bytes(max_body_bytes(state));

    let handler_state = state.clone();
    let endpoint = stridelabs_mcp::router(McpAuthLayer::new(verifier), config, move || {
        Ok(ParcelMcp::new(handler_state.clone()))
    })
    .layer(middleware::from_fn_with_state(state.clone(), upload_gate))
    .layer(middleware::from_fn_with_state(
        state.clone(),
        credential_gate,
    ));
    Some(
        Router::new()
            .merge(stridelabs_mcp::metadata_router(&resource))
            .merge(endpoint),
    )
}

/// The parcel user a verified principal acts as.
pub(crate) async fn caller(state: &AppState, principal: &Principal) -> Result<AuthUser, ToolError> {
    match principal.auth_method {
        AuthMethod::Jwt => {
            let provider = state
                .config
                .mcp
                .as_ref()
                .map(|m| m.provider.as_str())
                .ok_or_else(|| ToolError::internal("MCP is not configured"))?;
            auth::provider_user(
                state,
                provider,
                &principal.subject,
                principal.email.as_deref(),
                principal.name.as_deref().unwrap_or_default(),
                AuthVia::Mcp,
            )
            .await
            .map_err(tool_error)
        }
        _ => Err(ToolError::denied("unsupported credential")),
    }
}

/// An API error as the model should see it. Client errors carry messages
/// written for the caller already (they are the REST API's); anything else
/// is internal and stays out of the reply.
pub(crate) fn tool_error(e: AppError) -> ToolError {
    match e {
        AppError::Unauthorized(m) | AppError::Forbidden(m) | AppError::TooManyRequests(m) => {
            ToolError::denied(m)
        }
        AppError::BadRequest(m) | AppError::NotFound(m) | AppError::Conflict(m) => {
            ToolError::user(m)
        }
        AppError::Custom {
            status, message, ..
        } if status.is_client_error() => ToolError::user(message),
        other => {
            tracing::error!(error = %other, "MCP tool failed");
            ToolError::internal(other)
        }
    }
}

/// How long one tool call may run. A publish waits up to 30 s for an
/// upload slot and then writes blobs, so it gets more than the default.
pub(crate) const PUBLISH_TIMEOUT: Duration = Duration::from_secs(120);
