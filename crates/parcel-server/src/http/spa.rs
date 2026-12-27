//! Serving the built SPA (production; in dev, Vite serves the app).
//!
//! Every path the API doesn't claim falls through to the static directory,
//! and anything that isn't a file there gets `index.html` so client-side
//! routes (`/p/abc…`, `/account`) load. Unknown `/api/*` paths stay JSON 404s
//! instead of silently returning the app shell.

use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use tower::util::MapResponse;
use tower_http::services::{ServeDir, ServeFile};

use crate::config::Config;
use crate::error::AppError;
use crate::state::AppState;

/// Marks an answer as the shell in the place of a file that isn't there.
#[derive(Clone, Copy)]
struct Shell;

pub fn install(app: Router<AppState>, dir: &str, config: &Config) -> Router<AppState> {
    let index = std::path::Path::new(dir).join("index.html");
    let shell = MapResponse::new(ServeFile::new(index), |mut response: Response<_>| {
        response.extensions_mut().insert(Shell);
        response
    });
    let serve = ServeDir::new(dir)
        .append_index_html_on_directories(false)
        .fallback(shell);
    let csp = spa_csp(config);
    let static_service = Router::new()
        .fallback_service(serve)
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let csp = csp.clone();
            async move { with_static_headers(req, next, &csp).await }
        }));
    app.route("/api/{*rest}", any(api_not_found))
        .fallback_service(static_service)
}

/// A page of another origin that opens the web app, or is where a tab came
/// from, has no hold of its window. With one it could post messages to the
/// parcel in the viewer's frame, and a parcel that does what any message says
/// would act for the person looking at it. `same-origin` would also take away
/// the windows a parcel opens itself; `-allow-popups` leaves those alone.
///
/// Only here. The content host's pages need their own windows, and have a
/// `sandbox` policy, as `/embed` has: by the HTML standard such a page doesn't
/// load with this header in a tab of its own. Other answers of the app host
/// show no parcel.
const OPENER_POLICY: (HeaderName, HeaderValue) = (
    HeaderName::from_static("cross-origin-opener-policy"),
    HeaderValue::from_static("same-origin-allow-popups"),
);

async fn api_not_found() -> AppError {
    AppError::NotFound("no such API route".into())
}

/// The SPA only talks to itself (sign-in is server-side redirects), and
/// only frames the content origin.
fn spa_csp(config: &Config) -> String {
    let content = config.content_origin_str();
    format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; \
         frame-src {content}; frame-ancestors 'none'; base-uri 'self'; object-src 'none'"
    )
}

async fn with_static_headers(req: Request, next: Next, csp: &str) -> Response {
    // Vite fingerprints everything under /assets, so a file from there never
    // changes. The shell may come from there too, for a file that is gone or
    // was never there, and it changes with every release.
    let asset = req.uri().path().starts_with("/assets/");
    let mut response = next.run(req).await;
    let served = response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED;
    let immutable = asset && served && response.extensions().get::<Shell>().is_none();
    let headers = response.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    headers.insert(OPENER_POLICY.0, OPENER_POLICY.1);
    if let Ok(v) = HeaderValue::from_str(csp) {
        headers.insert(CONTENT_SECURITY_POLICY, v);
    }
    response
}
