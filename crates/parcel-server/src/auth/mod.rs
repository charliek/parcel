//! Request authentication.
//!
//! Four ways in, one result ([`AuthUser`]):
//!
//! * a web session cookie, issued by a sign-in's callback (see [`provider`]
//!   and [`cookie`]) — the web app;
//! * a parcel API token (`pcl_…`) — an older CLI that signed in through
//!   parcel's own device flow, and scripts that send one;
//! * an access token a sign-in provider issued to the command line's client
//!   there (see [`bearer`]) — a CLI that signed in at the provider;
//! * under `AUTH_MODE=dev`, no credential at all — a fixed local user.
//!
//! [`MaybeAuthUser`] is the optional form for routes that also serve public
//! parcels. It never downgrades a *bad* credential to anonymous: an invalid
//! token or an expired session gets a 401 (which also clears the cookie),
//! not a public view, so the client learns it was signed out.
//!
//! A command line's access token lasts minutes and may be read-only
//! ([`AuthVia::Cli`]). It must not make anything that outlives it or can do
//! more: no API token, no approved device login, and a page link only for as
//! long, and as much, as the token itself.

pub mod bearer;
pub mod cookie;
pub(crate) mod frame;
pub mod provider;

use std::sync::LazyLock;

use axum::extract::FromRequestParts;
use axum::http::header::{AUTHORIZATION, ORIGIN, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parcel_types::{ErrorBody, ErrorDetail};
use stridelabs_auth::{bearer_token, AppName, PatFormat};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::AuthMode;
use crate::db::{tokens, users, users::User};
use crate::error::AppError;
use crate::state::AppState;

/// Parcel's API-token format: `pcl_` + 32 alphanumerics; `pcl_` + 8 is the
/// non-secret display prefix.
pub static TOKEN_FORMAT: LazyLock<PatFormat> =
    LazyLock::new(|| PatFormat::new("pcl_").expect("`pcl_` is a valid token prefix"));

/// Parcel's name in the `User-Agent` of the key fetches stridelabs-auth makes
/// at a provider (for sign-in and for `/mcp`), so the provider's log shows which app
/// asked: slauth reads it to see who still uses a shape it is retiring.
pub static APP_NAME: LazyLock<AppName> =
    LazyLock::new(|| AppName::new("parcel").expect("`parcel` is a valid app name"));

/// What a token must hold to read parcels, and to change them: a command
/// line's on the API, a connector's on `/mcp`.
pub const SCOPE_READ: &str = "parcel:read";
pub const SCOPE_WRITE: &str = "parcel:write";

/// How the caller authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthVia {
    /// A web session cookie.
    Session,
    /// The id of the `api_tokens` row used.
    Token(Uuid),
    /// An MCP access token from the MCP provider (only on `/mcp`).
    Mcp,
    /// A command line's access token from a sign-in provider.
    Cli {
        /// It holds [`SCOPE_WRITE`].
        write: bool,
        expires_at: OffsetDateTime,
    },
    Dev,
}

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user: User,
    pub via: AuthVia,
    /// For sessions: the provider id it signed in with.
    pub provider: Option<String>,
}

impl AuthUser {
    /// Whether this credential may change what its person may change.
    pub fn may_write(&self) -> bool {
        !matches!(self.via, AuthVia::Cli { write: false, .. })
    }

    /// When the credential itself ends, for one that must leave nothing behind
    /// that lasts longer.
    pub fn ends_at(&self) -> Option<OffsetDateTime> {
        match self.via {
            AuthVia::Cli { expires_at, .. } => Some(expires_at),
            _ => None,
        }
    }

    /// Refuse a command line's token where a credential that outlives it, and
    /// that the provider can't end, would be made.
    pub fn may_make_tokens(&self) -> Result<(), AppError> {
        match self.via {
            AuthVia::Cli { .. } => Err(AppError::Forbidden(
                "a command-line sign-in can't create API tokens: sign in to Parcel on the web \
                 to do this"
                    .into(),
            )),
            _ => Ok(()),
        }
    }
}

/// Optional authentication: `None` only when no credential was sent.
pub struct MaybeAuthUser(pub Option<AuthUser>);

/// An authentication failure, which also clears a session cookie that
/// stopped working so the browser doesn't keep sending it.
pub struct AuthRejection {
    /// `None`: a 503, which `AppError` has no way to say.
    error: Option<AppError>,
    clear_cookie: Option<HeaderValue>,
}

impl AuthRejection {
    /// The provider that vouches for the credential can't be asked: the caller
    /// keeps it and tries again.
    fn unavailable() -> Self {
        Self {
            error: None,
            clear_cookie: None,
        }
    }
}

impl From<AppError> for AuthRejection {
    fn from(error: AppError) -> Self {
        Self {
            error: Some(error),
            clear_cookie: None,
        }
    }
}

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        let mut response = match self.error {
            Some(error) => error.into_response(),
            None => {
                let status = StatusCode::SERVICE_UNAVAILABLE;
                let error = ErrorDetail {
                    message: "the sign-in provider can't be reached to check this access token; \
                              try again in a moment"
                        .into(),
                    kind: status.canonical_reason().unwrap_or_default().into(),
                };
                (status, Json(ErrorBody { error })).into_response()
            }
        };
        if let Some(c) = self.clear_cookie {
            cookie::append(response.headers_mut(), [c]);
        }
        response
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, AuthRejection> {
        authenticate(parts, state)
            .await?
            .ok_or_else(|| AppError::Unauthorized("sign in or pass a bearer token".into()).into())
    }
}

impl FromRequestParts<AppState> for MaybeAuthUser {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, AuthRejection> {
        Ok(MaybeAuthUser(authenticate(parts, state).await?))
    }
}

async fn authenticate(parts: &Parts, state: &AppState) -> Result<Option<AuthUser>, AuthRejection> {
    let dev = state.config.auth_mode == AuthMode::Dev;
    if parts.headers.contains_key(AUTHORIZATION) {
        let raw = bearer_token(parts).map_err(AppError::from)?;
        if TOKEN_FORMAT.has_prefix(raw) {
            let agent = user_agent(&parts.headers);
            return Ok(Some(token_user(state, raw, &agent).await?));
        }
        if dev {
            // The dev bypass treats any other bearer as the dev user,
            // matching the header-less case.
            return Ok(Some(dev_user(state).await?));
        }
        return Ok(Some(bearer::cli_user(state, raw, &parts.method).await?));
    }
    if dev {
        return Ok(Some(dev_user(state).await?));
    }
    session_user(parts, state).await
}

/// The signed-in browser, if its session cookie is present and usable.
async fn session_user(parts: &Parts, state: &AppState) -> Result<Option<AuthUser>, AuthRejection> {
    let config = &state.config;
    let cookie = cookie::session(config);
    let Some(raw) = cookie.read(&parts.headers) else {
        return Ok(None);
    };
    // Only the app's own pages (and top-level navigations someone typed or
    // followed) speak with the session; a request from any other site —
    // including sibling subdomains, which SameSite treats as same-site —
    // is anonymous.
    let fetch_site = parts
        .headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok());
    if !matches!(fetch_site, None | Some("same-origin" | "none")) {
        return Ok(None);
    }
    let user = check_session(state, raw)
        .await
        .map_err(|problem| match problem {
            SessionProblem::NotGood => AuthRejection {
                error: Some(AppError::Unauthorized(
                    "your session has ended; sign in again".into(),
                )),
                clear_cookie: Some(cookie.clear()),
            },
            SessionProblem::Failed(e) => AppError::Internal(e).into(),
        })?;

    // CSRF: a state-changing request riding the cookie must come from the
    // app itself. Browsers send `Origin` on every non-GET fetch.
    let safe = matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe {
        let origin = parts.headers.get(ORIGIN).and_then(|v| v.to_str().ok());
        if origin != Some(config.app_origin_str().as_str()) {
            return Err(AppError::Forbidden("cross-origin request refused".into()).into());
        }
    }
    Ok(Some(user))
}

/// Why a session cookie names nobody.
enum SessionProblem {
    /// Forged, broken, expired or ended, or its user or provider is gone.
    NotGood,
    /// Parcel couldn't find out; the cookie may be fine.
    Failed(anyhow::Error),
}

/// The person a session cookie's value names, if the session still works. It
/// says nothing about whether the *request* may use the cookie: that is the
/// caller's to decide first, by `Sec-Fetch-Site` and `Origin`.
async fn check_session(state: &AppState, raw: &str) -> Result<AuthUser, SessionProblem> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let session = cookie::open_session(&state.config, raw, now).ok_or(SessionProblem::NotGood)?;
    let user = users::find_by_id(&state.db, session.user_id)
        .await
        .map_err(SessionProblem::Failed)?
        .filter(|u| u.disabled_at.is_none() && u.session_epoch == session.epoch)
        .ok_or(SessionProblem::NotGood)?;
    // A provider removed from config takes its sessions with it.
    if state.config.provider(&session.provider).is_none() {
        return Err(SessionProblem::NotGood);
    }
    Ok(AuthUser {
        user,
        via: AuthVia::Session,
        provider: Some(session.provider),
    })
}

/// The caller's `User-Agent` for a log line: printable ASCII, cut short.
pub(crate) fn user_agent(headers: &HeaderMap) -> String {
    let raw = headers.get(USER_AGENT).map_or(&b""[..], |v| v.as_bytes());
    raw.iter()
        .take(200)
        .map(|b| match b {
            b' '..=b'~' => char::from(*b),
            _ => '?',
        })
        .collect()
}

/// `user_agent` ([`user_agent`]) is for the log alone.
pub(crate) async fn token_user(
    state: &AppState,
    raw: &str,
    user_agent: &str,
) -> Result<AuthUser, AppError> {
    let hash = stridelabs_auth::pat::hash(raw);
    let invalid = || AppError::Unauthorized("invalid, revoked or expired token".into());
    let token = tokens::find_active_by_hash(&state.db, &hash)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(invalid)?;
    let user = users::find_by_id(&state.db, token.user_id)
        .await
        .map_err(AppError::Internal)?
        .filter(|u| u.disabled_at.is_none())
        .ok_or_else(invalid)?;
    // A token outlives its owner's account at the provider; requiring a
    // recent web sign-in is what lets offboarding there reach it.
    if let Some(max_age) = state.config.token_login_max_age {
        let age = OffsetDateTime::now_utc() - user.last_login_at;
        if state.config.auth_mode != AuthMode::Dev && age > max_age {
            return Err(AppError::Unauthorized(format!(
                "this token is paused: sign in to Parcel on the web ({}) to keep using it \
                 (tokens need a web sign-in at least every {} days)",
                state.config.app_origin_str(),
                max_age.as_secs() / 86400
            )));
        }
    }

    // Who still has one, before these tokens stop being accepted.
    tracing::info!(token = %token.id, user_agent, "old token used");

    // Last-used is informational; keep it off the request path.
    let db = state.db.clone();
    let token_id = token.id;
    tokio::spawn(async move {
        if let Err(e) = tokens::touch_last_used(&db, token_id).await {
            tracing::debug!(error = %e, "failed to stamp token last_used_at");
        }
    });

    Ok(AuthUser {
        user,
        via: AuthVia::Token(token.id),
        provider: None,
    })
}

/// The person behind an access token that `provider` issued for `subject`, to
/// a connector or to a command line (`via`). An identity seen before is that
/// user. The first use signs the person in as the web callback would, under
/// the same email and domain rules, since getting such a token is an
/// interactive sign-in at the provider; later calls only look the identity up.
pub async fn provider_user(
    state: &AppState,
    provider_id: &str,
    subject: &str,
    email: Option<&str>,
    name: &str,
    via: AuthVia,
) -> Result<AuthUser, AppError> {
    let provider = state.config.provider(provider_id).ok_or_else(|| {
        AppError::Internal(anyhow::anyhow!("provider {provider_id} not configured"))
    })?;
    let email = email.and_then(|e| parcel_types::normalize_email(e).ok());
    let domain_refused = || AppError::Forbidden("your email domain can't sign in to Parcel".into());
    let user = match users::find_by_identity(&state.db, provider_id, subject)
        .await
        .map_err(AppError::Internal)?
    {
        // The provider's allowed domains apply on every call, as they do
        // at every web sign-in, so narrowing them cuts connections off too.
        // The token's email counts only from a provider trusted to vouch
        // for it; otherwise, or when the token carries none (slauth releases
        // `email` only to a grant holding that scope, so a connector's
        // tokens have none), the one this identity's last web sign-in stored.
        // Never the user's: a sign-in through another provider replaces that
        // one, and would decide what this provider allows.
        Some(users::Identified {
            user,
            identity_email,
        }) => {
            let current = match email.as_deref() {
                Some(e) if provider.trust_email => e,
                _ => &identity_email,
            };
            if !provider.allows_domain(parcel_types::email_domain(current)) {
                return Err(domain_refused());
            }
            user
        }
        None => {
            // Access tokens carry no `email_verified`, so a first use can only
            // trust the address when the provider is trusted to.
            // Without one (slauth's connector tokens carry no `email` from
            // its plan 032 on) the person is created by a web sign-in first.
            let email = match email {
                Some(email) if provider.trust_email => email,
                _ => {
                    let what = match via {
                        AuthVia::Mcp => "connecting",
                        _ => "using the command line",
                    };
                    return Err(AppError::Unauthorized(format!(
                        "sign in to Parcel on the web ({}) once before {what}",
                        state.config.app_origin_str()
                    )));
                }
            };
            if !provider.allows_domain(parcel_types::email_domain(&email)) {
                return Err(domain_refused());
            }
            let user = users::sign_in(&state.db, provider_id, subject, &email, name)
                .await
                .map_err(AppError::Internal)?;
            let how = match via {
                AuthVia::Mcp => "signed in through MCP",
                _ => "signed in from the command line",
            };
            tracing::info!(user = %user.id, provider = %provider_id, "{how}");
            user
        }
    };
    if user.disabled_at.is_some() {
        return Err(AppError::Forbidden("this account is disabled".into()));
    }
    Ok(AuthUser {
        user,
        via,
        provider: Some(provider_id.to_string()),
    })
}

async fn dev_user(state: &AppState) -> Result<AuthUser, AppError> {
    let email = state.config.dev_auth_email.to_lowercase();
    let user = match users::find_by_identity(&state.db, "dev", &email)
        .await
        .map_err(AppError::Internal)?
    {
        Some(found) => found.user,
        None => users::sign_in(
            &state.db,
            "dev",
            &email,
            &email,
            &state.config.dev_auth_name,
        )
        .await
        .map_err(AppError::Internal)?,
    };
    Ok(AuthUser {
        user,
        via: AuthVia::Dev,
        provider: None,
    })
}
