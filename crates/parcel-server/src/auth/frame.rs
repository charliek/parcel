//! The one request from outside the app that a session cookie counts for: a
//! named app's page (`PARCEL_EMBED_ORIGINS`) showing a parcel in a frame
//! (`http::embed`).
//!
//! [`super::session_user`] ignores the cookie on every request from another
//! site. Here it counts, for one route, when the browser's own headers say
//! that a document of a named origin started a navigation of a frame. Both
//! signs are needed. Firefox and WebKit send the named origin's `Referer` for
//! a sandboxed document that has no origin at all, and any page on a sibling
//! host sends `same-site`.
//!
//! They say who *started* the request, not who frames the answer: that is for
//! `frame-ancestors`, on the page the link leads to.

use anyhow::anyhow;
use axum::extract::{MatchedPath, OriginalUri};
use axum::http::header::REFERER;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method};
use url::Url;

use super::{check_session, cookie, dev_user, AuthUser, SessionProblem};
use crate::config::{AuthMode, Config};
use crate::error::AppError;
use crate::http::embed::{EmbedRoute, ROUTE};
use crate::state::AppState;

/// Who asks, in a named app's frame. Only [`frame_caller`] makes one.
#[derive(Debug)]
pub(crate) struct FrameCaller(Result<AuthUser, Nobody>);

/// Why a request in a frame is nobody's. For the log alone: the answer is
/// the same for all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Nobody {
    /// The cookie doesn't count for this request.
    NotAFrame,
    /// There is no cookie.
    SignedOut,
    /// The cookie is broken, expired or ended, or its user or provider is gone.
    SessionNotGood,
}

impl FrameCaller {
    pub fn user(&self) -> Option<&AuthUser> {
        self.0.as_ref().ok()
    }

    pub fn nobody(&self) -> Option<Nobody> {
        self.0.as_ref().err().copied()
    }
}

/// Whether a page of a named app started this request: exactly one `Referer`,
/// an `http` or `https` address at one of the origins in
/// `PARCEL_EMBED_ORIGINS`. A page can leave its `Referer` out or cut it short,
/// never name another origin in it.
pub(crate) fn from_named_app(headers: &HeaderMap, config: &Config) -> bool {
    only(headers, REFERER.as_str())
        .and_then(|raw| Url::parse(raw).ok())
        // `Url` also finds an origin inside a `blob:` address, which no browser
        // sends as a `Referer`.
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| url.origin().ascii_serialization())
        .is_some_and(|origin| config.embed_origins.contains(&origin))
}

/// The person a request in a named app's frame comes from. `Err` is Parcel's
/// own failure. Every other credential is ignored: a frame can't send one.
///
/// [`EmbedRoute`] is what keeps this to `http/embed.rs`: no other module can
/// make one. The route is checked as well, though it says which pattern
/// matched, not which handler runs.
pub(crate) async fn frame_caller(
    _: EmbedRoute,
    parts: &Parts,
    state: &AppState,
) -> anyhow::Result<FrameCaller> {
    if !cookie_counts(parts, &state.config) {
        return Ok(FrameCaller(Err(Nobody::NotAFrame)));
    }
    if state.config.auth_mode == AuthMode::Dev {
        return match dev_user(state).await {
            Ok(user) => Ok(FrameCaller(Ok(user))),
            Err(AppError::Internal(e)) => Err(e),
            Err(e) => Err(anyhow!(e)),
        };
    }
    let cookie = cookie::session(&state.config);
    let Some(raw) = cookie.read(&parts.headers) else {
        return Ok(FrameCaller(Err(Nobody::SignedOut)));
    };
    match check_session(state, raw).await {
        Ok(user) => Ok(FrameCaller(Ok(user))),
        Err(SessionProblem::NotGood) => Ok(FrameCaller(Err(Nobody::SessionNotGood))),
        Err(SessionProblem::Failed(e)) => Err(e),
    }
}

/// `GET` on the embed route, started by a named app's page as a frame's
/// navigation within the site. A browser without fetch headers doesn't pass.
fn cookie_counts(parts: &Parts, config: &Config) -> bool {
    let matched = parts.extensions.get::<MatchedPath>();
    let received = parts
        .extensions
        .get::<OriginalUri>()
        .map_or(&parts.uri, |uri| &uri.0);
    parts.method == Method::GET
        && matched.is_some_and(|m| m.as_str() == ROUTE)
        && received.path().starts_with("/embed/")
        && only(&parts.headers, "sec-fetch-site") == Some("same-site")
        && only(&parts.headers, "sec-fetch-mode") == Some("navigate")
        && only(&parts.headers, "sec-fetch-dest") == Some("iframe")
        && from_named_app(&parts.headers, config)
}

/// A header's value when it is there exactly once, in readable text.
fn only<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}
