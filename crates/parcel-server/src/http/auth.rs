//! Browser sign-in: `/auth/login`, `/auth/callback[/<id>]`, `/auth/logout`.
//!
//! These are redirects and cookies for the web app, not API calls, so they
//! live outside `/api/v1` and its spec. The flow is OIDC authorization code
//! with PKCE and a nonce ([`Provider::web`]); the only state between the two
//! legs is a signed, ten-minute cookie (see [`cookie::LoginTx`]). Who may
//! sign in is decided here. Failures land on the SPA's `/signin?error=<code>`
//! page.

use axum::extract::{Path, Query, RawQuery, State};
use axum::http::header::{CACHE_CONTROL, LOCATION, ORIGIN};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parcel_types::{email_domain, normalize_email};
use serde::Deserialize;
use stridelabs_login::web::{local_path, WebError};
use stridelabs_login::Secret;
use time::OffsetDateTime;
use url::form_urlencoded;

use crate::auth::cookie::{self, Landing, Session};
use crate::auth::provider::Provider;
use crate::config::AuthMode;
use crate::db::users;
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(first_callback))
        .route("/auth/callback/{provider}", get(further_callback))
        .route("/auth/logout", post(logout))
}

/// A path on this origin to return to; anything else becomes `/`.
pub fn safe_return_to(raw: Option<&str>) -> String {
    raw.map_or("/", local_path).to_string()
}

fn encode(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn redirect(location: &str, cookies: impl IntoIterator<Item = HeaderValue>) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(
        LOCATION,
        HeaderValue::from_str(location).unwrap_or_else(|_| HeaderValue::from_static("/")),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    cookie::append(headers, cookies);
    response
}

/// Back to the sign-in page with a short reason code and, when known, the
/// provider it happened with (so the page can name it).
fn sign_in_page(
    state: &AppState,
    error: Option<&str>,
    provider: Option<&str>,
    return_to: &str,
) -> Response {
    let mut location = format!("/signin?return_to={}", encode(return_to));
    if let Some(e) = error {
        location.push_str(&format!("&error={e}"));
    }
    if let Some(p) = provider {
        location.push_str(&format!("&provider={}", encode(p)));
    }
    redirect(&location, [cookie::login(&state.config).clear()])
}

#[derive(Debug, Deserialize)]
struct LoginQuery {
    provider: Option<String>,
    return_to: Option<String>,
    login_hint: Option<String>,
}

/// The provider's address, and the cookie the browser comes back with.
async fn begin(
    state: &AppState,
    provider: &Provider,
    return_to: &str,
    login_hint: Option<&str>,
) -> Result<(Secret, HeaderValue), WebError> {
    let landing = |return_to: &str| Landing {
        provider: provider.config.id.clone(),
        return_to: return_to.to_string(),
    };
    let (url, pending) = provider.web.begin(landing(return_to), login_hint).await?;
    if let Ok(cookie) = cookie::set_login(&state.config, &pending) {
        return Ok((url, cookie));
    }
    // A long path can outgrow a cookie once it is JSON in base64, one full
    // of quotes above all, and browsers would drop it without a word. Landing
    // at home beats a sign-in that can't finish.
    let (url, pending) = provider.web.begin(landing("/"), login_hint).await?;
    let cookie =
        cookie::set_login(&state.config, &pending).map_err(|e| WebError::Data(e.to_string()))?;
    Ok((url, cookie))
}

async fn login(State(state): State<AppState>, Query(q): Query<LoginQuery>) -> Response {
    let return_to = safe_return_to(q.return_to.as_deref());
    if state.config.auth_mode == AuthMode::Dev {
        return redirect(&return_to, []);
    }
    let provider = match q.provider.as_deref() {
        Some(id) => state.provider(id),
        None if state.providers.len() == 1 => state.providers.first(),
        None => None,
    };
    let Some(provider) = provider else {
        return sign_in_page(&state, None, None, &return_to);
    };
    let login_hint = q
        .login_hint
        .as_deref()
        .and_then(|h| normalize_email(h).ok());

    match begin(&state, provider, &return_to, login_hint.as_deref()).await {
        Ok((url, cookie)) => redirect(url.expose(), [cookie]),
        Err(e) => {
            tracing::warn!(provider = %provider.config.id, error = %e, "sign-in could not begin");
            // Whatever is wrong with the discovery document, the provider
            // can't be used for now.
            let code = match e {
                WebError::Discovery(_) => "unavailable",
                _ => "failed",
            };
            sign_in_page(&state, Some(code), Some(&provider.config.id), &return_to)
        }
    }
}

/// What `/signin` shows for a sign-in that failed on the way back. Only the
/// words depend on it: nobody is signed in either way.
fn error_code(err: &WebError) -> &'static str {
    match err {
        WebError::NotThisSignIn | WebError::Expired => "expired",
        WebError::OtherIssuer => "issuer",
        WebError::Denied => "denied",
        // The provider is away, or something else answered for it.
        e if e.is_transient() => "unavailable",
        _ => "failed",
    }
}

/// `/auth/callback`: the first configured provider's.
async fn first_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    callback(&state, state.providers.first(), &headers, query).await
}

/// `/auth/callback/<id>`: a further provider's (`Config::auth_callback_url`).
/// The first one's id is as unknown here as one that isn't configured: a
/// provider has one address.
async fn further_callback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let provider = state.providers.iter().skip(1).find(|p| p.config.id == id);
    callback(&state, provider, &headers, query).await
}

/// `provider` is the one whose address the browser came back to.
async fn callback(
    state: &AppState,
    provider: Option<&Provider>,
    headers: &HeaderMap,
    query: Option<String>,
) -> Response {
    let config = &state.config;
    let Some(tx) = cookie::login(config)
        .read(headers)
        .and_then(|raw| cookie::open_login(config, raw))
    else {
        return sign_in_page(state, Some("expired"), None, "/");
    };
    let landing = tx.data();
    let refused = |code: &str| {
        sign_in_page(
            state,
            Some(code),
            Some(&landing.provider),
            &landing.return_to,
        )
    };
    // Only a sign-in begun at this address's own provider, or another one's
    // code could be sent here (the mix-up attack). `finish` checks the issuer
    // too, but a cookie made before parcel used it names none.
    let Some(provider) = provider.filter(|p| p.config.id == landing.provider) else {
        tracing::warn!(
            provider = %landing.provider,
            "sign-in refused: it came back to another provider's address"
        );
        return refused("expired");
    };

    let signed_in = match provider
        .web
        .finish(&tx, query.as_deref().unwrap_or_default())
        .await
    {
        Ok(s) => s,
        Err(e) => {
            let (id, error) = (&provider.config.id, provider.explain(&e));
            match e {
                // The person's doing, or anybody's who makes up a callback.
                WebError::Denied | WebError::NotThisSignIn | WebError::Expired => {
                    tracing::info!(provider = %id, %error, "sign-in not finished");
                }
                _ => tracing::warn!(provider = %id, %error, "sign-in failed"),
            }
            return refused(error_code(&e));
        }
    };
    let identity = &signed_in.identity;
    let Ok(email) = normalize_email(identity.email.as_deref().unwrap_or_default()) else {
        tracing::info!(provider = %landing.provider, "sign-in refused: no usable email");
        return refused("unverified");
    };
    // Shares and domain rules go by email, so it must be one the provider
    // vouches for.
    if !identity.email_verified && !provider.config.trust_email {
        tracing::info!(provider = %landing.provider, "sign-in refused: email not verified");
        return refused("unverified");
    }
    if !provider.config.allows_domain(email_domain(&email)) {
        tracing::info!(provider = %landing.provider, domain = %email_domain(&email), "sign-in refused: domain not allowed");
        return refused("domain");
    }

    let user = match users::sign_in(
        &state.db,
        &landing.provider,
        &identity.subject,
        &email,
        identity.name.as_deref().unwrap_or_default(),
    )
    .await
    {
        Ok(u) => u,
        Err(e) => {
            tracing::error!(error = %e, "recording sign-in failed");
            return refused("failed");
        }
    };
    if user.disabled_at.is_some() {
        return refused("disabled");
    }
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let ttl = i64::try_from(config.session_ttl.as_secs()).unwrap_or(i64::MAX);
    let session = Session {
        user_id: user.id,
        epoch: user.session_epoch,
        issued_at: now,
        expires_at: now.saturating_add(ttl),
        provider: landing.provider.clone(),
    };
    tracing::info!(user = %user.id, provider = %landing.provider, "signed in");
    // Replace or clear the logout hint, so an earlier sign-in's ID token is
    // never handed to this provider.
    let hint = provider
        .config
        .provider_logout
        .then(|| cookie::set_hint(config, signed_in.id_token.expose()))
        .flatten()
        .unwrap_or_else(|| cookie::hint(config).clear());
    redirect(
        &landing.return_to,
        [
            cookie::set_session(config, &session),
            cookie::login(config).clear(),
            hint,
        ],
    )
}

#[derive(Debug, Deserialize)]
struct LogoutQuery {
    #[serde(default)]
    everywhere: bool,
}

#[derive(serde::Serialize)]
struct LogoutResponse {
    /// Where to send the browser next: the provider's logout page, or `/`.
    redirect: String,
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LogoutQuery>,
) -> Result<Response, AppError> {
    let config = &state.config;
    let origin = headers.get(ORIGIN).and_then(|v| v.to_str().ok());
    if origin != Some(config.app_origin_str().as_str()) {
        return Err(AppError::Forbidden("cross-origin request refused".into()));
    }
    let (session_cookie, hint_cookie) = (cookie::session(config), cookie::hint(config));
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let session = session_cookie
        .read(&headers)
        .and_then(|raw| cookie::open_session(config, raw, now));
    // Only a session that still works may end the others: an old cookie
    // from before an earlier "everywhere" can't keep signing its user out.
    if let (true, Some(s)) = (q.everywhere, &session) {
        users::bump_session_epoch(&state.db, s.user_id, s.epoch).await?;
    }
    let home = format!("{}/", config.app_origin_str());
    let mut redirect = "/".to_string();
    if let Some(provider) = session
        .as_ref()
        .and_then(|s| state.provider(&s.provider))
        .filter(|p| p.config.provider_logout)
    {
        let hint = hint_cookie.read(&headers);
        match provider.web.end_session_url(hint, &home).await {
            Ok(Some(url)) => redirect = url.expose().to_string(),
            Ok(None) => {}
            // Signed out of Parcel all the same.
            Err(e) => {
                tracing::warn!(provider = %provider.config.id, error = %e, "no provider logout");
            }
        }
    }
    let mut response = Json(LogoutResponse { redirect }).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    cookie::append(
        response.headers_mut(),
        [session_cookie.clear(), hint_cookie.clear()],
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::safe_return_to;

    #[test]
    fn return_to_stays_on_this_origin() {
        assert_eq!(safe_return_to(Some("/p/abc?v=2#x")), "/p/abc?v=2#x");
        for bad in [
            None,
            Some(""),
            Some("https://evil.example/"),
            Some("//evil.example"),
            Some("/\\evil.example"),
            Some("/a\\b"),
            Some("/a\nb"),
            Some("p/abc"),
        ] {
            assert_eq!(safe_return_to(bad), "/", "{bad:?}");
        }
    }
}
