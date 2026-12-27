//! `/embed/…`: a parcel's address for another app's frame.
//!
//! A named app (`PARCEL_EMBED_ORIGINS`) puts `/embed` before a parcel's own
//! path and frames that. Someone who may see the parcel is sent on to a fresh
//! content link; anybody else gets one page that says it can't be shown here,
//! the same whatever the reason, with a link to the parcel in Parcel. Nothing
//! is looked up for a page of an app that isn't named. PLAN.md, "Parcels in
//! other apps' frames".
//!
//! The router stands outside `security_headers()`, whose `X-Frame-Options`
//! and `Referrer-Policy` would undo it, so it sets its own headers, around
//! every answer it gives. One handler takes every method and every path under
//! `/embed`, so nothing is answered by default.

use std::fmt::Write as _;

use std::ops::RangeInclusive;

use axum::extract::{OriginalUri, Request, State};
use axum::http::header::{
    ALLOW, CACHE_CONTROL, CONTENT_SECURITY_POLICY, LOCATION, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use parcel_types::ids::{ParcelRef, RefTarget};
use parcel_types::ParcelAccess;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use url::form_urlencoded;

use crate::auth::frame::{frame_caller, from_named_app, FrameCaller, Nobody};
use crate::auth::AuthUser;
use crate::content::markdown::escape_html;
use crate::content::token::Scope;
use crate::error::AppError;
use crate::http::parcels::{link_scope, mint_view};
use crate::http::server::body_cap;
use crate::http::{slugs, views};
use crate::state::AppState;

/// The one route a session cookie counts for in a frame.
pub(crate) const ROUTE: &str = "/embed/{*rest}";

/// What `auth::frame::frame_caller` asks for, so that nothing outside this
/// file can call it: nobody else can make one. It is made once, for the one
/// handler, and never handed on.
pub(crate) struct EmbedRoute(());

/// The embed routes with their own headers, to merge into the app outside its
/// header layer; `None` when no app is named.
pub fn router(state: &AppState) -> Option<Router> {
    let config = &state.config;
    if config.embed_origins.is_empty() {
        return None;
    }
    // `sandbox` without `allow-same-origin` or `allow-scripts`: the refusal is
    // the only page at the app's origin that another site can frame, and this
    // way it has no origin, whatever the framing app forgets. The popup words
    // are for its one link.
    let policy = format!(
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; \
         sandbox allow-popups allow-popups-to-escape-sandbox; frame-ancestors {}",
        config.frame_ancestors()
    );
    let policy = HeaderValue::from_str(&policy).expect("origins are plain ASCII");
    let fixed = HeaderValue::from_static;
    Some(
        Router::new()
            .route("/embed", any(embed))
            .route("/embed/", any(embed))
            .route(ROUTE, any(embed))
            .with_state(state.clone())
            // No body is ever read. The headers go around the limit, so that
            // its 413 has them too.
            .layer(RequestBodyLimitLayer::new(body_cap(config)))
            .layer(set(CONTENT_SECURITY_POLICY, policy))
            .layer(set(X_CONTENT_TYPE_OPTIONS, fixed("nosniff")))
            // The embed address must not travel on to the content host.
            .layer(set(REFERRER_POLICY, fixed("no-referrer")))
            .layer(set(CACHE_CONTROL, fixed("no-store"))),
    )
}

fn set(name: axum::http::HeaderName, value: HeaderValue) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, value)
}

/// Why the parcel isn't shown. Logged by name; the person sees one page.
#[derive(Debug)]
enum Refusal {
    NotAGet,
    NotANamedApp,
    BadAddress,
    Failed(anyhow::Error),
    /// The caller may see the parcel.
    NoSuchVersionOrPage,
    Nobody(Nobody),
    NoAccess,
}

impl Refusal {
    /// `otherwise`, unless `error` says that Parcel itself failed.
    fn unless_failed(error: AppError, otherwise: Refusal) -> Refusal {
        match error {
            AppError::Internal(e) => Refusal::Failed(e),
            e if e.status().is_server_error() => Refusal::Failed(anyhow::Error::new(e)),
            _ => otherwise,
        }
    }

    fn reason(&self) -> &'static str {
        match self {
            Refusal::NotAGet => "not a GET",
            Refusal::NotANamedApp => "not a named app",
            Refusal::BadAddress => "bad address",
            Refusal::Failed(_) => "failed",
            Refusal::NoSuchVersionOrPage => "no such version or page",
            Refusal::Nobody(Nobody::NotAFrame) => "not a frame request",
            Refusal::Nobody(Nobody::SignedOut) => "signed out",
            Refusal::Nobody(Nobody::SessionNotGood) => "session not good",
            Refusal::NoAccess => "no access or no such parcel",
        }
    }
}

async fn embed(State(state): State<AppState>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let address = address(&parts);
    match content_link(&state, &parts, address.as_ref()).await {
        Ok(url) => match HeaderValue::from_str(&url) {
            Ok(mut location) => {
                // A capability: kept out of any `Debug` of the headers.
                location.set_sensitive(true);
                (StatusCode::FOUND, [(LOCATION, location)]).into_response()
            }
            Err(e) => refuse(&state, address.as_ref(), &Refusal::Failed(e.into())),
        },
        Err(refusal) => refuse(&state, address.as_ref(), &refusal),
    }
}

/// The content link for this request, or the first reason there is none.
/// Nothing is looked up before the last of the early returns.
async fn content_link(
    state: &AppState,
    parts: &Parts,
    address: Option<&ParcelRef>,
) -> Result<String, Refusal> {
    if parts.method != Method::GET {
        return Err(Refusal::NotAGet);
    }
    if !from_named_app(&parts.headers, &state.config) {
        return Err(Refusal::NotANamedApp);
    }
    let address = address.ok_or(Refusal::BadAddress)?;

    let caller = frame_caller(EmbedRoute(()), parts, state)
        .await
        .map_err(Refusal::Failed)?;
    let user = caller.user();
    let found = match &address.target {
        RefTarget::Id(id) => views::readable(state, id, user).await,
        RefTarget::Slug { handle, slug } => {
            slugs::resolve_slug(state, user, handle.as_deref(), slug).await
        }
    };
    let (row, access) = found.map_err(|e| Refusal::unless_failed(e, no_access(&caller)))?;
    let scope = frame_scope(access, user);
    let page = address.page.as_deref();
    let link = mint_view(state, &row, user, scope, address.version, page)
        .await
        .map_err(|e| Refusal::unless_failed(e, Refusal::NoSuchVersionOrPage))?;
    Ok(link.content_url)
}

fn no_access(caller: &FrameCaller) -> Refusal {
    caller.nobody().map_or(Refusal::NoAccess, Refusal::Nobody)
}

/// What a link in another app's frame may do: exactly what it may in Parcel's
/// own viewer, so that an owner's page that saves there saves here (the
/// owner's decision, plan 005). This is the one place that decides it.
fn frame_scope(access: ParcelAccess, caller: Option<&AuthUser>) -> Scope {
    link_scope(access, caller)
}

/// The parcel an embed address names: `/embed` and then exactly an address of
/// Parcel's viewer, read from the path as it was received.
///
/// [`ParcelRef::parse`] is made for what people paste. It finds a parcel inside
/// a longer path, and falls back to the current version when it can't read the
/// one asked for. So its answer is written back and has to be the same path.
fn address(parts: &Parts) -> Option<ParcelRef> {
    let uri = parts
        .extensions
        .get::<OriginalUri>()
        .map_or(&parts.uri, |uri| &uri.0);
    // The slash stays on: without it a bare slug would parse, as the
    // caller's own.
    let path = uri.path().strip_prefix("/embed")?;
    let query = uri.query().unwrap_or_default();
    let version = version_and_page_once(query)?;
    let parsed = ParcelRef::parse(&format!("{path}?{query}"))?;

    let written = parsed.viewer_path()?;
    let same = written.eq_ignore_ascii_case(path.strip_suffix('/').unwrap_or(path));
    let version_in_range = parsed.version.is_none_or(|v| VERSIONS.contains(&v));
    let version_is_plain = match parsed.target {
        // The path carries it, and an id address ignores `?v=`, as the viewer
        // does.
        RefTarget::Id(_) => true,
        RefTarget::Slug { .. } => parsed.version.map(|v| v.to_string()).as_deref() == version,
    };
    (same && version_in_range && version_is_plain).then_some(parsed)
}

/// The versions the web app's viewer takes: nine digits at most
/// (`frontend/src/lib/ids.ts`, `parseVersionParam`). The refusal page links to
/// the viewer, which would call a larger one no address of a parcel.
const VERSIONS: RangeInclusive<i32> = 1..=999_999_999;

/// Check that `v` and `page` are each there once at most, spelt plainly and
/// with a value; `Some` of the raw `v`. The parser takes the last of several
/// and the viewer the first, and only the viewer sees through `%70age`.
fn version_and_page_once(query: &str) -> Option<Option<&str>> {
    let (mut version, mut page) = (None, None);
    for pair in query.split('&') {
        let Some((key, _)) = form_urlencoded::parse(pair.as_bytes()).next() else {
            continue;
        };
        let seen = match &*key {
            "v" => &mut version,
            "page" => &mut page,
            _ => continue,
        };
        let value = pair.strip_prefix(&*key)?.strip_prefix('=')?;
        if seen.replace(value).is_some() {
            return None;
        }
    }
    Some(version)
}

/// The page for whoever can't be shown the parcel. It is made from the
/// address alone, so it can't say which reason it was.
fn refuse(state: &AppState, address: Option<&ParcelRef>, refusal: &Refusal) -> Response {
    let reason = refusal.reason();
    let status = match refusal {
        Refusal::Failed(e) => {
            tracing::error!(reason, error = %format!("{e:#}"), "parcel not shown in a frame");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        Refusal::NotAGet => {
            tracing::info!(reason, "parcel not shown in a frame");
            StatusCode::METHOD_NOT_ALLOWED
        }
        _ => {
            tracing::info!(reason, "parcel not shown in a frame");
            StatusCode::NOT_FOUND
        }
    };
    let mut link = state.config.app_origin_str();
    match address.and_then(|a| Some((a, a.viewer_path()?))) {
        Some((address, path)) => {
            let _ = write!(link, "{path}{}", viewer_query(address));
        }
        None => link.push('/'),
    }
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>This parcel can't be shown here</title>\
         <style>:root{{color-scheme:light dark}}body{{font:16px/1.5 system-ui,sans-serif;\
         display:grid;place-items:center;min-height:100vh;margin:0;padding:16px;\
         box-sizing:border-box;text-align:center}}p{{margin:0 0 12px}}</style></head>\
         <body><div><p>This parcel can't be shown here. Signing in to Parcel may help.</p>\
         <a href=\"{}\" target=\"_blank\" rel=\"noopener\">Open it in Parcel</a></div></body></html>",
        escape_html(&link)
    );
    let mut response = (status, Html(html)).into_response();
    if status == StatusCode::METHOD_NOT_ALLOWED {
        response
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET"));
    }
    response
}

/// The query of the viewer's address: the page, and for a clean address the
/// version, which an id address has in its path.
fn viewer_query(address: &ParcelRef) -> String {
    let mut rest = address.clone();
    if matches!(rest.target, RefTarget::Id(_)) {
        rest.version = None;
    }
    rest.url_suffix()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::*;
    use crate::auth::cookie::{self, Session};
    use crate::auth::MaybeAuthUser;
    use crate::config::Config;
    use crate::storage::MemoryBlobStore;

    /// A database nobody answers at: a session that is looked up fails, so
    /// "nobody" below means that it wasn't.
    fn state() -> AppState {
        let config = Config {
            embed_origins: vec!["https://falconer.test".into()],
            ..Config::default()
        };
        let db = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://nobody@127.0.0.1:9/none")
            .unwrap();
        AppState::with_parts(
            config,
            db,
            reqwest::Client::new(),
            Arc::new(MemoryBlobStore::default()),
        )
    }

    /// A request with everything right for the embed route but its path, and
    /// then changed.
    async fn answer(
        app: Router,
        state: &AppState,
        path: &str,
        change: impl FnOnce(&mut Request),
    ) -> String {
        let session = Session {
            user_id: uuid::Uuid::nil(),
            epoch: 0,
            issued_at: 0,
            expires_at: i64::from(i32::MAX),
            provider: "test".into(),
        };
        let cookie = format!(
            "{}={}",
            cookie::session(&state.config).name(),
            cookie::seal_session(&state.config, &session)
        );
        let mut request = Request::builder()
            .uri(path)
            .header("cookie", cookie)
            .header("referer", "https://falconer.test/")
            .header("sec-fetch-site", "same-site")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "iframe")
            .body(Body::empty())
            .unwrap();
        change(&mut request);
        let response = app.oneshot(request).await.unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await;
        String::from_utf8(bytes.unwrap().to_vec()).unwrap()
    }

    /// Who the frame rule says is asking. Only this module can write this.
    async fn who(State(state): State<AppState>, request: Request) -> String {
        let (mut parts, _) = request.into_parts();
        if let Some(received) = parts.headers.remove("test-received") {
            let received = received.to_str().unwrap().parse().unwrap();
            parts.extensions.insert(OriginalUri(received));
        }
        match frame_caller(EmbedRoute(()), &parts, &state).await {
            Ok(caller) => format!("{:?}", caller.nobody()),
            Err(_) => "looked it up".into(),
        }
    }

    #[tokio::test]
    async fn the_cookie_counts_for_no_other_route_under_embed() {
        let state = state();
        let app = Router::new()
            .route(ROUTE, any(who))
            .route("/embed/other", any(who))
            .route("/elsewhere", any(who))
            .with_state(state.clone());
        for (path, expected) in [
            ("/embed/p/abcdefghijkm", "looked it up"),
            ("/embed/other", "Some(NotAFrame)"),
            ("/elsewhere", "Some(NotAFrame)"),
        ] {
            let who = answer(app.clone(), &state, path, |_| {}).await;
            assert_eq!(who, expected, "{path}");
        }
        // What the handler has refused before it asks is refused here too.
        let changes: [fn(&mut Request); 3] = [
            |r| *r.method_mut() = Method::POST,
            |r| drop(r.headers_mut().remove("referer")),
            |r| {
                let elsewhere = HeaderValue::from_static("/p/abcdefghijkm");
                r.headers_mut().insert("test-received", elsewhere);
            },
        ];
        for (i, change) in changes.into_iter().enumerate() {
            let who = answer(app.clone(), &state, "/embed/p/abcdefghijkm", change).await;
            assert_eq!(who, "Some(NotAFrame)", "{i}");
        }
    }

    /// axum merges what is registered on one pattern, and a `get` runs instead
    /// of our `any`. Such a handler breaks the address and gains nobody.
    #[tokio::test]
    async fn a_second_handler_on_the_route_gets_nobody() {
        async fn other(MaybeAuthUser(user): MaybeAuthUser) -> String {
            format!("other: {:?}", user.map(|u| u.user.id))
        }
        let state = state();
        let second = Router::new()
            .route(ROUTE, get(other))
            .with_state(state.clone());
        let app = router(&state).unwrap().merge(second);
        let body = answer(app, &state, "/embed/p/abcdefghijkm", |_| {}).await;
        assert_eq!(body, "other: None");
    }

    /// What the compiler can't hold (CLAUDE.md, invariant 10): one maker of an
    /// `EmbedRoute`, one caller of `frame_caller`, one handler, and no other
    /// route under `/embed`.
    #[test]
    fn the_exception_is_used_in_one_place() {
        fn sources(dir: &std::path::Path, found: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    // Without the tests, and without comments.
                    let code: String = text
                        .split("#[cfg(test)]\nmod ")
                        .next()
                        .unwrap()
                        .lines()
                        .filter(|l| !l.trim_start().starts_with("//"))
                        .collect();
                    found.push((path.display().to_string(), code));
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        assert!(files.len() > 40);
        let places = |what: &str| -> Vec<String> {
            let mut list = Vec::new();
            for (path, code) in &files {
                for _ in code.matches(what) {
                    let name = std::path::Path::new(path).strip_prefix(&root).unwrap();
                    list.push(name.display().to_string());
                }
            }
            list.sort();
            list
        };
        let here = "http/embed.rs";
        let made = places("struct EmbedRoute(());").len();
        assert_eq!(made, 1, "declared once, and made once:");
        assert_eq!(places("EmbedRoute(())"), [here, here]);
        assert_eq!(places("frame_caller("), ["auth/frame.rs", here]);
        assert_eq!(
            places("check_session("),
            ["auth/frame.rs", "auth/mod.rs", "auth/mod.rs"]
        );
        // The three routes here; the one in `frame.rs` is a comparison.
        assert_eq!(
            places("\"/embed"),
            ["auth/frame.rs", here, here, here, here]
        );
        for route in ["\"/embed\"", "\"/embed/\"", "ROUTE"] {
            let registered = format!(".route({route}, any(embed))");
            assert_eq!(places(&registered), [here], "{route}");
        }
        assert_eq!(places("ROUTE,"), [here], "and nobody else registers it");
    }
}
