//! Parcels in other apps' frames (`PARCEL_EMBED_ORIGINS`): what content
//! responses say about who may frame them, with the setting off and on.

mod common;

use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use common::*;
use parcel_types::{PublishResult, ViewGrant};
use serde_json::json;

/// The app the operator names, and a second one.
const NAMED: &str = "https://falconer.test";
const SECOND: &str = "https://second.test:8443";

/// The whole content policy with nobody named, written out: a longer list
/// after it, or a changed sandbox, isn't this.
const POLICY_OFF: &str = "sandbox allow-scripts allow-forms allow-popups \
    allow-popups-to-escape-sandbox allow-modals allow-downloads; \
    frame-ancestors https://parcel.test";

async fn embed_app() -> TestApp {
    TestApp::with_config(|c| c.embed_origins = vec![NAMED.into(), SECOND.into()]).await
}

/// A parcel with a Markdown entry, a page, a stylesheet and a further
/// Markdown file.
async fn publish(app: &TestApp, owner: &Person, visibility: &str) -> String {
    let form = Form::new()
        .metadata(json!({"title": "Embedded", "visibility": visibility, "entry": "index.html"}))
        .file("index.html", PAGE)
        .file("docs/more.html", "<!doctype html><p>more")
        .file("notes.md", "# Notes")
        .file("style.css", "p{}");
    let r = app
        .post_multipart("/api/v1/parcels", Some(&owner.token), &form)
        .await;
    let published: PublishResult = expect_json(r, StatusCode::CREATED).await;
    published.parcel.id
}

async fn viewer_link(app: &TestApp, who: Option<&Person>, id: &str) -> ViewGrant {
    let r = app
        .get(
            &format!("/api/v1/parcels/{id}/view"),
            who.map(|p| p.token.as_str()),
        )
        .await;
    expect_json(r, StatusCode::OK).await
}

fn policy(headers: &HeaderMap) -> Vec<&str> {
    headers
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect()
}

/// Every kind of answer the content host gives: those that are documents (or
/// a 304 for one) and carry the policy, and those that never had one.
async fn content_answers(app: &TestApp) -> (Vec<(String, Response)>, Vec<(String, Response)>) {
    let owner = person("owner");
    let id = publish(app, &owner, "private").await;
    let link = viewer_link(app, Some(&owner), &id).await.content_url;
    let dir = link.strip_suffix("index.html").unwrap().to_string();
    let get = |path: &str, extra: &[(&'static str, &'static str)]| {
        let (url, extra) = (format!("{dir}{path}"), extra.to_vec());
        async move { app.get_content(&url, &extra).await }
    };
    let page = get("index.html", &[]).await;
    let etag = page.headers()[header::ETAG].to_str().unwrap().to_string();
    let not_modified = app.get_content(&link, &[("if-none-match", &etag)]).await;
    assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
    let expired = parcel_server::content::grant_url(
        &app.state,
        &id,
        1,
        "index.html",
        parcel_server::content::token::Scope::Owner,
        Some(time::OffsetDateTime::now_utc() - time::Duration::minutes(1)),
    )
    .0;
    // A public link after the parcel is private again.
    let withdrawn = parcel_server::content::grant_url(
        &app.state,
        &id,
        1,
        "index.html",
        parcel_server::content::token::Scope::Public,
        None,
    )
    .0;
    let documents = vec![
        ("page", page),
        ("304", not_modified),
        ("file", get("style.css", &[]).await),
        ("markdown", get("notes.md", &[]).await),
        (
            "rendered markdown",
            get("notes.md", &[("sec-fetch-dest", "iframe")]).await,
        ),
        ("no such file", get("nothing.html", &[]).await),
        ("expired", app.get_content(&expired, &[]).await),
        ("withdrawn", app.get_content(&withdrawn, &[]).await),
        (
            "bad link",
            app.content_request(axum::http::Method::GET, "/v/x.y/index.html", None)
                .await,
        ),
        (
            "nothing here",
            app.content_request(axum::http::Method::GET, "/embed/p/x", None)
                .await,
        ),
    ];
    let path = url::Url::parse(&dir).unwrap().path().to_string();
    let data = path.replacen("/v/", "/d/", 1);
    let data = data.trim_end_matches('/').to_string();
    let helper = format!("/_parcel/helper.{}.js", app.state.helper.hash);
    let mut others = Vec::new();
    for (name, path) in [
        ("to the folder", path.trim_end_matches('/').to_string()),
        ("to the entry", path.clone()),
        ("helper", helper),
        ("health", "/health/live".to_string()),
        ("data", data.clone()),
        ("a collection", format!("{data}/votes")),
        ("no such item", format!("{data}/votes/a")),
    ] {
        let r = app
            .content_request(axum::http::Method::GET, &path, None)
            .await;
        others.push((name.to_string(), r));
    }
    // Each is the case its name says.
    let statuses: Vec<u16> = documents.iter().map(|(_, r)| r.status().as_u16()).collect();
    assert_eq!(statuses, [200, 304, 200, 200, 200, 404, 403, 403, 404, 404]);
    let statuses: Vec<u16> = others.iter().map(|(_, r)| r.status().as_u16()).collect();
    assert_eq!(statuses, [302, 302, 200, 200, 200, 200, 404]);
    let named = |list: Vec<(&str, Response)>| {
        list.into_iter()
            .map(|(n, r)| (n.to_string(), r))
            .collect::<Vec<_>>()
    };
    (named(documents), others)
}

#[tokio::test]
async fn with_nobody_named_only_the_app_may_frame_content() {
    let app = TestApp::new().await;
    let (documents, others) = content_answers(&app).await;
    for (what, r) in &documents {
        assert_eq!(policy(r.headers()), [POLICY_OFF], "{what}");
        assert!(r.headers().get(header::X_FRAME_OPTIONS).is_none(), "{what}");
    }
    for (what, r) in &others {
        assert!(policy(r.headers()).is_empty(), "{what}");
    }
}

#[tokio::test]
async fn named_apps_may_frame_content_after_the_app_itself() {
    let app = embed_app().await;
    let expected = format!("{POLICY_OFF} {NAMED} {SECOND}");
    let (documents, others) = content_answers(&app).await;
    for (what, r) in &documents {
        assert_eq!(policy(r.headers()), [expected.as_str()], "{what}");
        assert!(r.headers().get(header::X_FRAME_OPTIONS).is_none(), "{what}");
    }
    // Not documents: they had no policy before, and have none now.
    for (what, r) in &others {
        assert!(policy(r.headers()).is_empty(), "{what}");
    }
}
