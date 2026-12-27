//! What the built-SPA mount (`http::spa`) answers: hashed assets cached
//! forever, the app shell revalidated on every load, client-side routes
//! served the shell, and unknown `/api/*` paths kept as JSON 404s; and that
//! each says who may keep hold of its window. Pinned since tower-http 0.7, whose `ServeDir` adds strong `ETag`s and 304s.

mod common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use common::*;

const SHELL: &str = "<!doctype html><title>parcel</title>";
const ASSET: &str = "console.log('app');";
const ASSET_PATH: &str = "/assets/app-abc123.js";

/// The app plus the directory it serves, which lives as long as this does.
struct Spa {
    app: TestApp,
    _dir: tempfile::TempDir,
}

async fn spa() -> Spa {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), SHELL).unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/app-abc123.js"), ASSET).unwrap();
    std::fs::write(dir.path().join("robots.txt"), "robots").unwrap();
    let static_dir = dir.path().to_str().unwrap().to_string();
    let app = TestApp::with_config(|c| c.static_dir = Some(static_dir)).await;
    Spa { app, _dir: dir }
}

async fn get(app: &TestApp, path: &str, if_none_match: Option<&str>) -> Response {
    let mut req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::HOST, "parcel.test");
    if let Some(etag) = if_none_match {
        req = req.header(header::IF_NONE_MATCH, etag);
    }
    app.send(req.body(Body::empty()).unwrap()).await
}

fn header_of(response: &Response, name: header::HeaderName) -> &str {
    response
        .headers()
        .get(&name)
        .unwrap_or_else(|| panic!("no {name} header"))
        .to_str()
        .unwrap()
}

/// A strong validator, then a 304 for it that keeps the caching headers.
async fn revalidates(app: &TestApp, path: &str, cache_control: &str) {
    let first = expect_status(get(app, path, None).await, StatusCode::OK).await;
    let etag = header_of(&first, header::ETAG).to_string();
    assert!(!etag.starts_with("W/"), "{path}: weak ETag {etag}");

    let again = get(app, path, Some(&etag)).await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED, "{path}");
    assert_eq!(header_of(&again, header::ETAG), etag, "{path}");
    assert_eq!(
        header_of(&again, header::CACHE_CONTROL),
        cache_control,
        "{path}"
    );
    assert!(body_bytes(again).await.is_empty(), "{path}");
}

#[tokio::test]
async fn hashed_assets_are_immutable() {
    let spa = spa().await;
    let app = &spa.app;
    let response = expect_status(get(app, ASSET_PATH, None).await, StatusCode::OK).await;
    assert_eq!(
        header_of(&response, header::CACHE_CONTROL),
        "public, max-age=31536000, immutable"
    );
    assert!(header_of(&response, header::CONTENT_TYPE).contains("javascript"));
    assert!(header_of(&response, header::CONTENT_SECURITY_POLICY).contains("frame-src"));
    assert_eq!(body_bytes(response).await, ASSET.as_bytes());

    revalidates(app, ASSET_PATH, "public, max-age=31536000, immutable").await;
}

#[tokio::test]
async fn the_shell_is_revalidated_on_every_load() {
    let spa = spa().await;
    let app = &spa.app;
    for path in [
        "/",
        "/p/abc123",
        "/account",
        // In the place of a file: one that isn't there, as an old release's
        // is, and one that is (tower-http 0.7 has no file with a slash after
        // it; 0.6 served the file).
        "/assets/missing.js",
        &format!("{ASSET_PATH}/"),
        "/assets/",
        "/assets/index.html",
    ] {
        let response = expect_status(get(app, path, None).await, StatusCode::OK).await;
        assert_eq!(
            header_of(&response, header::CACHE_CONTROL),
            "no-cache",
            "{path}"
        );
        assert!(
            header_of(&response, header::CONTENT_TYPE).starts_with("text/html"),
            "{path}"
        );
        assert_eq!(body_bytes(response).await, SHELL.as_bytes(), "{path}");
        revalidates(app, path, "no-cache").await;
    }
}

/// A browser that has one of the two and asks for the other gets it whole, with
/// its own caching, and no 304 for what it has.
#[tokio::test]
async fn the_shell_and_an_asset_are_never_taken_for_each_other() {
    let spa = spa().await;
    let app = &spa.app;
    let missing = "/assets/missing.js";
    let shell = header_of(&get(app, missing, None).await, header::ETAG).to_string();
    let asset = header_of(&get(app, ASSET_PATH, None).await, header::ETAG).to_string();
    assert_ne!(shell, asset);
    for (path, etag, cache_control, body) in [
        (missing, &asset, "no-cache", SHELL),
        (
            ASSET_PATH,
            &shell,
            "public, max-age=31536000, immutable",
            ASSET,
        ),
    ] {
        let r = expect_status(get(app, path, Some(etag)).await, StatusCode::OK).await;
        assert_eq!(
            header_of(&r, header::CACHE_CONTROL),
            cache_control,
            "{path}"
        );
        assert_eq!(body_bytes(r).await, body.as_bytes(), "{path}");
    }
    // What isn't the file isn't kept either.
    let request = Request::builder()
        .method(Method::POST)
        .uri(ASSET_PATH)
        .header(header::HOST, "parcel.test")
        .body(Body::empty())
        .unwrap();
    let refused = app.send(request).await;
    assert_eq!(refused.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(header_of(&refused, header::CACHE_CONTROL), "no-cache");
}

/// No page of another origin keeps hold of a window with the web app in it.
/// One header, on every answer that comes from the static directory; what
/// doesn't have it is in `embed_routes.rs` and `embed.rs`.
#[tokio::test]
async fn nobody_else_keeps_hold_of_the_web_app() {
    let only_popups_of_its_own = |r: &Response, what: &str| {
        let found: Vec<_> = r
            .headers()
            .get_all("cross-origin-opener-policy")
            .iter()
            .collect();
        assert_eq!(found, ["same-origin-allow-popups"], "{what}");
    };
    let spa = spa().await;
    let app = &spa.app;
    let ask = |method: Method, path: &str| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "parcel.test")
            .body(Body::empty())
            .unwrap();
        app.send(request)
    };
    for path in [
        "/",
        "/p/abc123",
        "/signin",
        // Nobody's address: the app's script says so, in a 200.
        "/no/such/page",
        // Embedding is off here, so this is another of those.
        "/embed/p/abc123",
        ASSET_PATH,
        "/assets/missing.js",
        "/robots.txt",
    ] {
        let whole = expect_status(get(app, path, None).await, StatusCode::OK).await;
        only_popups_of_its_own(&whole, path);
        // A browser that has the page from before the header takes it from the 304.
        let again = get(app, path, Some(header_of(&whole, header::ETAG))).await;
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED, "{path}");
        only_popups_of_its_own(&again, path);
        let head = expect_status(ask(Method::HEAD, path).await, StatusCode::OK).await;
        only_popups_of_its_own(&head, path);
    }
    let refused = ask(Method::POST, "/").await;
    assert_eq!(refused.status(), StatusCode::METHOD_NOT_ALLOWED);
    only_popups_of_its_own(&refused, "the static service's own refusal");
}

#[tokio::test]
async fn unknown_api_paths_stay_json_404s() {
    let spa = spa().await;
    let app = &spa.app;
    let response = get(app, "/api/v1/no-such-route", None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(header_of(&response, header::CONTENT_TYPE).starts_with("application/json"));
}
