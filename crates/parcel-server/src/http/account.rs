//! `/api/v1/info` (public server description) and `/api/v1/me`.

use axum::extract::State;
use axum::Json;
use parcel_types::slugs::normalize_handle;
use parcel_types::{AuthInfo, AuthProvider, CliSignIn, ErrorBody, Me, ServerInfo, UpdateMeRequest};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::auth::AuthUser;
use crate::config::AuthMode;
use crate::db::{handles, parcels};
use crate::error::{slug_error, AppError, AppResult};
use crate::state::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_info))
        .routes(routes!(get_me, update_me))
}

#[utoipa::path(
    get,
    path = "/info",
    tag = "account",
    description = "Unauthenticated description of this server: origins, the sign-in \
        providers the web app offers (and how a command line signs in at each), whether public \
        links are allowed, limits, and allowed file extensions.",
    responses((status = 200, body = ServerInfo))
)]
async fn get_info(State(state): State<AppState>) -> Json<ServerInfo> {
    let c = &state.config;
    Json(ServerInfo {
        name: "parcel".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        app_origin: c.app_origin_str(),
        content_origin: c.content_origin_str(),
        auth: AuthInfo {
            mode: c.auth_mode.as_str().into(),
            providers: match c.auth_mode {
                AuthMode::Oidc => c
                    .providers
                    .iter()
                    .map(|p| AuthProvider {
                        id: p.id.clone(),
                        label: p.label.clone(),
                        cli: p.cli.as_ref().map(|cli| CliSignIn {
                            issuer: p.issuer.clone(),
                            client_id: cli.client_id.clone(),
                            scopes: cli.scopes.clone(),
                            resource: p.resource.clone(),
                            revokes_one: cli.revokes_one,
                        }),
                    })
                    .collect(),
                AuthMode::Dev => Vec::new(),
            },
        },
        allow_public: c.allow_public,
        limits: c.limits.clone(),
        allowed_extensions: parcel_types::media::allowed_extensions()
            .into_iter()
            .map(String::from)
            .collect(),
        features: parcel_types::FEATURES
            .iter()
            .map(|f| f.to_string())
            .collect(),
    })
}

#[utoipa::path(
    get,
    path = "/me",
    tag = "account",
    description = "The signed-in user, what they are storing, and the limits that apply.",
    security(("bearer" = [])),
    responses((status = 200, body = Me), (status = 401, body = ErrorBody))
)]
async fn get_me(State(state): State<AppState>, caller: AuthUser) -> AppResult<Json<Me>> {
    Ok(Json(me(&state, caller).await?))
}

#[utoipa::path(
    patch,
    path = "/me",
    tag = "account",
    description = "Change the signed-in user's handle (the `@<handle>` in their parcels' clean \
        URLs). The old handle stays theirs and keeps resolving, so existing links keep working; \
        taking one of your own old handles back makes it current again.",
    request_body = UpdateMeRequest,
    security(("bearer" = [])),
    responses(
        (status = 200, body = Me),
        (status = 400, body = ErrorBody, description = "Not a valid handle"),
        (status = 401, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The handle is taken"),
    )
)]
async fn update_me(
    State(state): State<AppState>,
    caller: AuthUser,
    Json(body): Json<UpdateMeRequest>,
) -> AppResult<Json<Me>> {
    if let Some(raw) = body.handle.as_deref() {
        let handle = normalize_handle(raw).map_err(slug_error)?;
        let renamed = handles::rename(&state.db, caller.user.id, &caller.user.email, &handle)
            .await?
            .map_err(|_| AppError::Conflict("that handle is taken".into()))?;
        if renamed.is_some() {
            tracing::info!(user = %caller.user.id, "handle changed");
        }
    }
    Ok(Json(me(&state, caller).await?))
}

async fn me(state: &AppState, caller: AuthUser) -> AppResult<Me> {
    let (usage, handle) = tokio::try_join!(
        parcels::usage(&state.db, caller.user.id),
        handles::allocate(&state.db, caller.user.id, &caller.user.email),
    )?;
    Ok(Me {
        id: caller.user.id.to_string(),
        email: caller.user.email,
        name: caller.user.name,
        usage,
        limits: state.config.limits.clone(),
        signed_in_with: caller
            .provider
            .as_deref()
            .and_then(|id| state.config.provider(id))
            .map(|p| p.label.clone()),
        handle,
    })
}
