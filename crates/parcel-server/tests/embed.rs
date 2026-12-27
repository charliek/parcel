//! Parcels in other apps' frames (`PARCEL_EMBED_ORIGINS`): what content
//! responses say about who may frame them, with the setting off and on, and
//! the embed address: who gets a content link there, for which addresses and
//! which requests, and the one answer everybody else gets.
//! (`embed_routes.rs` has the other half: that no other route is so generous.)

mod common;

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::Response;
use common::access::{cli_provider, cli_token};
use common::frame::*;
use common::*;
use parcel_server::auth::cookie::{self, Session};
use parcel_server::content::token::{self, ContentClaims, Scope};
use parcel_types::{PublishResult, ViewGrant};
use serde_json::json;

/// The whole content policy with nobody named, written out: a longer list
/// after it, or a changed sandbox, isn't this.
const POLICY_OFF: &str = "sandbox allow-scripts allow-forms allow-popups \
    allow-popups-to-escape-sandbox allow-modals allow-downloads; \
    frame-ancestors https://parcel.test";

/// A server with the setting on, without a web app and with one. It takes a
/// command line's tokens too, so that there is a good credential to ignore.
async fn both_apps() -> Vec<(TestApp, Option<tempfile::TempDir>)> {
    twice(|c| {
        c.embed_origins = vec![NAMED.into(), SECOND.into()];
        cli_provider(c);
    })
    .await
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

/// A parcel keeps the windows it opens, also to pages of its own: nothing on
/// the content host has the web app's `Cross-Origin-Opener-Policy`, with which
/// a page with a `sandbox` policy wouldn't load in a tab of its own, by the
/// HTML standard.
fn no_opener_policy(answers: &[(String, Response)]) {
    for (what, r) in answers {
        let found = r.headers().get("cross-origin-opener-policy");
        assert!(found.is_none(), "{what}");
    }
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
    for (app, _dir) in twice(|_| ()).await {
        policies_with_nobody_named(app).await;
    }
}

async fn policies_with_nobody_named(app: TestApp) {
    let (documents, others) = content_answers(&app).await;
    no_opener_policy(&documents);
    no_opener_policy(&others);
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
    for (app, _dir) in both_apps().await {
        policies_with_two_named(app).await;
    }
}

async fn policies_with_two_named(app: TestApp) {
    let expected = format!("{POLICY_OFF} {NAMED} {SECOND}");
    let (documents, others) = content_answers(&app).await;
    no_opener_policy(&documents);
    no_opener_policy(&others);
    for (what, r) in &documents {
        assert_eq!(policy(r.headers()), [expected.as_str()], "{what}");
        assert!(r.headers().get(header::X_FRAME_OPTIONS).is_none(), "{what}");
    }
    // Not documents: they had no policy before, and have none now.
    for (what, r) in &others {
        assert!(policy(r.headers()).is_empty(), "{what}");
    }
}

// ---- the address ----------------------------------------------------------

/// The refusal page's policy, and the redirect's: written out whole.
const EMBED_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; \
    form-action 'none'; sandbox allow-popups allow-popups-to-escape-sandbox; \
    frame-ancestors https://parcel.test https://falconer.test https://second.test:8443";

/// A person with a session cookie, as a browser holds it.
struct SignedIn {
    person: Person,
    cookie: String,
}

async fn signed_in(app: &TestApp, name: &str) -> SignedIn {
    let person = person(name);
    let who = person.token.strip_prefix("test-user:").unwrap();
    let (sub, email) = who.split_once(':').unwrap();
    let cookie = app.session_cookie(sub, email).await;
    SignedIn { person, cookie }
}

/// What a content link allows, and the file it names.
fn opened(app: &TestApp, link: &str) -> (ContentClaims, String) {
    let url = url::Url::parse(link).unwrap();
    assert_eq!(url.host_str(), Some(CONTENT_HOST));
    let rest = url.path().strip_prefix("/v/").unwrap();
    let (token, path) = rest.split_once('/').unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let claims = token::verify(&app.state.config.content_signing_key, token, now).unwrap();
    (claims, path.to_string())
}

async fn share(app: &TestApp, owner: &Person, id: &str, email: &str, role: &str) {
    let r = app
        .put_json(
            &format!("/api/v1/parcels/{id}/shares/{email}"),
            Some(&owner.token),
            &json!({"role": role}),
        )
        .await;
    expect_status(r, StatusCode::OK).await;
}

async fn user_id(app: &TestApp, email: &str) -> uuid::Uuid {
    sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

/// Whoever may see a parcel gets, in the frame, the link Parcel's own viewer
/// would get, and it opens.
#[tokio::test]
async fn whoever_may_see_the_parcel_gets_the_viewers_link() {
    for (app, _dir) in both_apps().await {
        let owner = signed_in(&app, "owner").await;
        let (viewer, commenter) = (
            signed_in(&app, "viewer").await,
            signed_in(&app, "commenter").await,
        );
        let stranger = signed_in(&app, "stranger").await;
        let private = publish(&app, &owner.person, "private").await;
        let internal = publish(&app, &owner.person, "internal").await;
        let public = publish(&app, &owner.person, "public").await;
        share(
            &app,
            &owner.person,
            &private,
            &viewer.person.email,
            "viewer",
        )
        .await;
        share(
            &app,
            &owner.person,
            &private,
            &commenter.person.email,
            "commenter",
        )
        .await;
        let member = |id| Scope::Member(id);
        for (what, id, who, scope) in [
            ("owner", &private, Some(&owner), Scope::Owner),
            (
                "viewer",
                &private,
                Some(&viewer),
                member(user_id(&app, &viewer.person.email).await),
            ),
            (
                "commenter",
                &private,
                Some(&commenter),
                member(user_id(&app, &commenter.person.email).await),
            ),
            (
                "internal",
                &internal,
                Some(&stranger),
                member(user_id(&app, &stranger.person.email).await),
            ),
            ("public, owner", &public, Some(&owner), Scope::Owner),
            (
                "public, signed in",
                &public,
                Some(&stranger),
                member(user_id(&app, &stranger.person.email).await),
            ),
            ("public, nobody", &public, None, Scope::Public),
        ] {
            let mut request = Ask::frame(&format!("/embed/p/{id}"));
            if let Some(who) = who {
                request = request.cookie(&who.cookie);
            }
            let answer = ask(&app, &request).await;
            assert_eq!(answer.status, StatusCode::FOUND, "{what}");
            let (claims, path) = opened(&app, answer.location());
            assert_eq!((claims.scope, claims.version), (scope, 1), "{what}");
            assert_eq!(path, "index.html");
            let viewers = viewer_link(&app, who.map(|w| &w.person), id).await;
            let (theirs, _) = opened(&app, &viewers.content_url);
            assert_eq!(
                (&claims.parcel_id, claims.scope, claims.version),
                (&theirs.parcel_id, theirs.scope, theirs.version),
                "{what}"
            );
            assert!((claims.expires_at - theirs.expires_at).abs() < 30, "{what}");
            // The page, then a file beside it.
            let page = app.get_content(answer.location(), &[]).await;
            assert_eq!(page.status(), StatusCode::OK, "{what}");
            let beside = answer.location().replace("index.html", "style.css");
            let file = app.get_content(&beside, &[]).await;
            assert_eq!(body_bytes(file).await, b"p{}", "{what}");
        }
        // Another credential neither helps nor harms.
        for bad in [
            &b"Bearer nonsense"[..],
            b"Bearer pcl_x",
            b"\xff",
            b"Basic x",
        ] {
            let request = Ask::frame(&format!("/embed/p/{private}"))
                .cookie(&owner.cookie)
                .and("authorization", bad);
            assert_eq!(ask(&app, &request).await.status, StatusCode::FOUND);
        }
    }
}

/// Everybody else gets the refusal page, whatever is wrong with them, and no
/// cookie is touched. (`one_refusal_whatever_the_reason` compares the bytes.)
#[tokio::test]
async fn a_session_that_is_no_good_is_nobody() {
    for (app, _dir) in both_apps().await {
        sessions_that_are_no_good(app).await;
    }
}

async fn sessions_that_are_no_good(app: TestApp) {
    let owner = signed_in(&app, "owner").await;
    let id = publish(&app, &owner.person, "private").await;
    let friend = signed_in(&app, "friend").await;
    let path = format!("/embed/p/{id}");

    let session = |change: &dyn Fn(&mut Session)| {
        let raw = owner.cookie.split_once('=').unwrap().1;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut session = cookie::open_session(&app.state.config, raw, now).unwrap();
        change(&mut session);
        let sealed = cookie::seal_session(&app.state.config, &session);
        format!("__Host-parcel_session={sealed}")
    };
    for (what, cookie) in [
        ("broken", "__Host-parcel_session=x".to_string()),
        ("forged", format!("{}x", owner.cookie)),
        ("expired", session(&|s| s.expires_at = s.issued_at - 1)),
        ("ended", session(&|s| s.epoch -= 1)),
        ("no such user", session(&|s| s.user_id = uuid::Uuid::nil())),
        ("provider gone", session(&|s| s.provider = "gone".into())),
    ] {
        let (answer, reason) = refused(&app, &Ask::frame(&path).cookie(&cookie)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{what}");
        assert_eq!(reason, "session not good", "{what}");
        assert!(answer.header("set-cookie").is_none(), "{what}");
    }
    let (_, reason) = refused(&app, &Ask::frame(&path)).await;
    assert_eq!(reason, "signed out");

    // A share, withdrawn.
    share(&app, &owner.person, &id, &friend.person.email, "viewer").await;
    let theirs = Ask::frame(&path).cookie(&friend.cookie);
    assert_eq!(ask(&app, &theirs).await.status, StatusCode::FOUND);
    let shares = format!("/api/v1/parcels/{id}/shares/{}", friend.person.email);
    let r = app.delete(&shares, Some(&owner.person.token)).await;
    expect_status(r, StatusCode::NO_CONTENT).await;
    let (_, reason) = refused(&app, &theirs).await;
    assert_eq!(reason, "no access or no such parcel");

    // An account turned off.
    let own = Ask::frame(&path).cookie(&owner.cookie);
    assert_eq!(ask(&app, &own).await.status, StatusCode::FOUND);
    sqlx::query("UPDATE users SET disabled_at = now() WHERE email = $1")
        .bind(&owner.person.email)
        .execute(&app.pool)
        .await
        .unwrap();
    let (answer, reason) = refused(&app, &own).await;
    assert_eq!(reason, "session not good");
    assert!(answer.header("set-cookie").is_none());
}

/// When the session can't be checked the caller isn't "nobody": that would
/// show an owner of a public parcel a link that doesn't save.
#[tokio::test]
async fn a_failed_session_check_is_parcels_own_failure() {
    for (app, _dir) in both_apps().await {
        a_failed_session_check(app).await;
    }
}

async fn a_failed_session_check(app: TestApp) {
    let owner = signed_in(&app, "owner").await;
    let id = publish(&app, &owner.person, "public").await;
    let request = Ask::frame(&format!("/embed/p/{id}"));
    sqlx::query("ALTER TABLE users RENAME COLUMN session_epoch TO broken")
        .execute(&app.pool)
        .await
        .unwrap();
    assert_eq!(ask(&app, &request).await.status, StatusCode::FOUND);
    let (answer, reason) = refused(&app, &request.cookie(&owner.cookie)).await;
    assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(reason, "failed");
    assert!(answer.header("set-cookie").is_none());
}

/// A parcel with two versions, a slug and a page, whose handle and slug have
/// each been changed once.
struct Site {
    id: String,
    owner: SignedIn,
}

async fn site(app: &TestApp) -> Site {
    let owner = signed_in(app, "ada").await;
    let handle = format!("ada-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let rename = |to: String| {
        let token = owner.person.token.clone();
        async move {
            let r = app
                .patch_json("/api/v1/me", Some(&token), &json!({ "handle": to }))
                .await;
            expect_status(r, StatusCode::OK).await;
        }
    };
    rename(format!("{handle}-old")).await;
    let id = publish(app, &owner.person, "private").await;
    patched(app, &owner.person, &id, json!({"slug": "team/old-plan"})).await;
    patched(app, &owner.person, &id, json!({"slug": "team/plan"})).await;
    rename(handle).await;
    let form = Form::new()
        .metadata(json!({}))
        .file("index.html", PAGE)
        .file("docs/more.html", "<!doctype html><p>more");
    let r = app
        .post_multipart(
            &format!("/api/v1/parcels/{id}/versions"),
            Some(&owner.person.token),
            &form,
        )
        .await;
    expect_status(r, StatusCode::CREATED).await;
    Site { id, owner }
}

async fn handle_of(app: &TestApp, who: &Person) -> String {
    let me: parcel_types::Me = expect_json(
        app.get("/api/v1/me", Some(&who.token)).await,
        StatusCode::OK,
    )
    .await;
    me.handle
}

/// The table of good addresses (PLAN.md): each is answered as Parcel's viewer
/// answers the same address without `/embed`.
#[tokio::test]
async fn good_addresses_are_the_viewers_own() {
    for (app, _dir) in both_apps().await {
        let Site { id, owner } = site(&app).await;
        let handle = handle_of(&app, &owner.person).await;
        let capital = handle.replace("ada", "Ada");
        for (path, version, page) in [
            (format!("/p/{id}"), 2, "index.html"),
            (format!("/p/{id}/"), 2, "index.html"),
            (format!("/p/{id}/v/1"), 1, "index.html"),
            (format!("/p/{id}/v/1/"), 1, "index.html"),
            (format!("/p/{id}?page=docs/more.html"), 2, "docs/more.html"),
            (
                format!("/p/{id}/v/1?page=docs%2Fmore.html"),
                1,
                "docs/more.html",
            ),
            // The pin of an id address is in its path.
            (format!("/p/{id}?v=1"), 2, "index.html"),
            (format!("/p/{id}/v/1?v=2"), 1, "index.html"),
            (format!("/p/{id}?v=x"), 2, "index.html"),
            (format!("/@{handle}/team/plan"), 2, "index.html"),
            (format!("/@{handle}/team/plan/"), 2, "index.html"),
            (format!("/@{handle}/team/plan?v=1"), 1, "index.html"),
            (
                format!("/@{handle}/team/plan?v=1&page=docs/more.html"),
                1,
                "docs/more.html",
            ),
            (format!("/@{capital}/Team/Plan"), 2, "index.html"),
            // Names it had before.
            (format!("/@{handle}/team/old-plan"), 2, "index.html"),
            (format!("/@{handle}-old/team/plan?v=1"), 1, "index.html"),
            // Keys the viewer doesn't know either.
            (format!("/p/{id}?utm=1&vv=2&&x"), 2, "index.html"),
        ] {
            let request = Ask::frame(&format!("/embed{path}")).cookie(&owner.cookie);
            let answer = ask(&app, &request).await;
            assert_eq!(answer.status, StatusCode::FOUND, "{path}: {}", answer.body);
            let (claims, file) = opened(&app, answer.location());
            assert_eq!(
                (claims.parcel_id.as_str(), claims.version, file.as_str()),
                (id.as_str(), version, page),
                "{path}"
            );
        }
        // Good addresses of what isn't there.
        for path in [
            format!("/p/{id}/v/3"),
            format!("/p/{id}/v/999999999"),
            format!("/@{handle}/team/plan?v=999999999"),
            format!("/p/{id}?page=nothing.html"),
            format!("/p/{id}?page=style.css"),
            format!("/@{handle}/team/plan?v=3"),
        ] {
            let request = Ask::frame(&format!("/embed{path}")).cookie(&owner.cookie);
            let (answer, reason) = refused(&app, &request).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(reason, "no such version or page", "{path}");
        }
    }
}

/// The table of bad addresses, with the database closed: each is refused
/// before anything is looked up.
#[tokio::test]
async fn bad_addresses_are_refused_unseen() {
    for (app, _dir) in both_apps().await {
        let Site { id, owner } = site(&app).await;
        let h = handle_of(&app, &owner.person).await;
        app.pool.close().await;
        let bad = [
            "/embed".into(),
            "/embed/".into(),
            "/embed?page=x".into(),
            "/embed/plan".into(),
            "/embed/team/plan".into(),
            format!("/embed/{id}"),
            "/embed/p".into(),
            "/embed/p/".into(),
            "/embed/p/short".into(),
            format!("/embed/x/p/{id}"),
            format!("/embed//p/{id}"),
            format!("/embed/p//{id}"),
            format!("/embed/p/{id}//"),
            format!("/embed/../p/{id}"),
            format!("/embed/./p/{id}"),
            format!("/embed/p/{id}/v"),
            format!("/embed/p/{id}/v/"),
            format!("/embed/p/{id}/v/x"),
            format!("/embed/p/{id}/v/03"),
            format!("/embed/p/{id}/v/+3"),
            format!("/embed/p/{id}/v/0"),
            format!("/embed/p/{id}/v/-1"),
            // One more than the viewer takes, the last a version can be, and
            // one no version can be.
            format!("/embed/p/{id}/v/1000000000"),
            format!("/embed/p/{id}/v/2147483647"),
            format!("/embed/p/{id}/v/99999999999"),
            format!("/embed/@{h}/team/plan?v=1000000000"),
            format!("/embed/@{h}/team/plan?v=2147483647"),
            format!("/embed/@{h}/team/plan?v=99999999999"),
            format!("/embed/p/{id}/v/1/x"),
            format!("/embed/p/{id}/x"),
            format!("/embed/https://parcel.test/p/{id}"),
            format!("/embed/embed/p/{id}"),
            format!("/embed/@{h}"),
            format!("/embed/@{h}/"),
            format!("/embed/x/@{h}/team/plan"),
            format!("/embed/@{h}//team/plan"),
            format!("/embed/%40{h}/team/plan"),
            format!("/embed/@{h}/team%2Fplan"),
            format!("/embed/p%2F{id}"),
            format!("/embed/p/{id}%2Fv%2F1"),
            format!("/embed/p/{id}%00"),
            "/embed/%ff".into(),
            format!("/embed/@{h}/team/plan?v=0"),
            format!("/embed/@{h}/team/plan?v=-1"),
            format!("/embed/@{h}/team/plan?v=+3"),
            format!("/embed/@{h}/team/plan?v=%2B3"),
            format!("/embed/@{h}/team/plan?v=%33"),
            format!("/embed/@{h}/team/plan?v=03"),
            format!("/embed/@{h}/team/plan?v="),
            format!("/embed/@{h}/team/plan?v"),
            format!("/embed/@{h}/team/plan?v=x"),
            format!("/embed/@{h}/team/plan?v=1&v=1"),
            format!("/embed/@{h}/team/plan?%76=1"),
            format!("/embed/p/{id}?v=1&v=2"),
            format!("/embed/p/{id}?page=index.html&page=index.html"),
            format!("/embed/p/{id}?page"),
            format!("/embed/p/{id}?page="),
            format!("/embed/p/{id}?page=../x"),
            format!("/embed/p/{id}?page=docs/../../x"),
            format!("/embed/p/{id}?page=a%00b"),
            format!("/embed/p/{id}?page=%zz"),
            format!("/embed/p/{id}?page=%f"),
            format!("/embed/p/{id}?%70age=index.html"),
        ];
        for path in &bad {
            let request = Ask::frame(path).cookie(&owner.cookie);
            let (answer, reason) = refused(&app, &request).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(reason, "bad address", "{path}");
            assert!(
                answer.body.contains("href=\"https://parcel.test/\""),
                "{path}"
            );
        }
        // Any other method, before the address and the sender are looked at.
        for method in [
            "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "PURGE",
        ] {
            for path in [
                "/embed",
                "/embed/",
                "/embed/plan",
                &format!("/embed/p/{id}"),
            ] {
                for ask in [Ask::frame(path), Ask::plain(path)] {
                    let ask = ask.method(method.parse().unwrap()).cookie(&owner.cookie);
                    let (answer, reason) = refused(&app, &ask).await;
                    assert_eq!(
                        answer.status,
                        StatusCode::METHOD_NOT_ALLOWED,
                        "{method} {path}"
                    );
                    assert_eq!(answer.header("allow"), Some("GET"), "{method} {path}");
                    assert_eq!(reason, "not a GET", "{method} {path}");
                }
            }
        }
    }
}

/// What isn't the embed route answers as it does with the setting off.
#[tokio::test]
async fn neighbouring_paths_are_not_the_embed_route() {
    for (app, dir) in both_apps().await {
        let owner = signed_in(&app, "owner").await;
        let id = publish(&app, &owner.person, "public").await;
        let off = TestApp::over(app.pool.clone(), |c| {
            c.static_dir = dir.as_ref().map(|d| d.path().to_str().unwrap().into());
        })
        .await;
        for path in [
            format!("//embed/p/{id}"),
            format!("/%65mbed/p/{id}"),
            format!("/embed%2Fp/{id}"),
            format!("/x/../embed/p/{id}"),
            format!("/Embed/p/{id}"),
            format!("/embedx/p/{id}"),
            format!("/api/embed/p/{id}"),
            format!("/p/{id}"),
            "/".into(),
        ] {
            let request = Ask::frame(&path).cookie(&owner.cookie);
            let answer = ask(&app, &request).await;
            assert_eq!(answer, ask(&off, &request).await, "{path}");
            assert_eq!(answer.header("x-frame-options"), Some("DENY"), "{path}");
        }
        // Off, the address itself is one of them.
        let request = Ask::frame(&format!("/embed/p/{id}")).cookie(&owner.cookie);
        let answer = ask(&off, &request).await;
        if dir.is_some() {
            assert_eq!(answer.status, StatusCode::OK);
            assert_eq!(answer.body, SHELL);
            let policy = answer.header("content-security-policy").unwrap();
            assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
        } else {
            assert_eq!(answer.status, StatusCode::NOT_FOUND);
            assert!(answer.body.contains("\"not found\""), "{}", answer.body);
        }
        // And on the content host there is no such thing.
        let content = app
            .content_request(Method::GET, &format!("/embed/p/{id}"), None)
            .await;
        assert_eq!(content.status(), StatusCode::NOT_FOUND);
        assert!(content.headers().get("location").is_none());
    }
}

/// The frame rule: a private parcel, its owner's good cookie, and one thing
/// wrong with the request at a time.
#[tokio::test]
async fn the_cookie_counts_only_for_a_named_apps_frame() {
    for (app, _dir) in both_apps().await {
        let owner = signed_in(&app, "owner").await;
        let id = publish(&app, &owner.person, "private").await;
        let good = Ask::frame(&format!("/embed/p/{id}")).cookie(&owner.cookie);

        let mut unframed: Vec<(String, Ask)> = Vec::new();
        for (name, others) in [
            (
                "sec-fetch-site",
                &["same-origin", "none", "cross-site", "Same-Site", ""][..],
            ),
            (
                "sec-fetch-mode",
                &[
                    "cors",
                    "no-cors",
                    "same-origin",
                    "websocket",
                    "nested-navigate",
                ],
            ),
            (
                "sec-fetch-dest",
                &[
                    "object",
                    "embed",
                    "document",
                    "empty",
                    "frame",
                    "fencedframe",
                    "script",
                ],
            ),
        ] {
            let right = FRAME.iter().find(|(k, _)| *k == name).unwrap().1;
            unframed.push((format!("no {name}"), good.clone().without(name)));
            unframed.push((format!("{name} twice"), good.clone().and(name, right)));
            for other in others {
                let ask = good.clone().with(name, other);
                unframed.push((format!("{name}: {other}"), ask));
            }
        }
        for (what, request) in &unframed {
            let (answer, reason) = refused(&app, request).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{what}");
            assert_eq!(reason, "not a frame request", "{what}");
        }
        // The cookie doesn't count then; the named app still may show what
        // anybody may see, and its owner is anybody.
        let public = publish(&app, &owner.person, "public").await;
        for (what, request) in &unframed {
            let mut request = request.clone();
            request.path = format!("/embed/p/{public}");
            let answer = ask(&app, &request).await;
            assert_eq!(answer.status, StatusCode::FOUND, "{what}");
            let scope = opened(&app, answer.location()).0.scope;
            assert_eq!(scope, Scope::Public, "{what}");
        }

        let mut elsewhere = vec![
            ("no referer".to_string(), good.clone().without("referer")),
            (
                "referer twice".into(),
                good.clone().and("referer", "https://falconer.test/"),
            ),
        ];
        for other in [
            &b"null"[..],
            b"",
            b"/",
            b"falconer.test",
            b"about:srcdoc",
            b"https://falconer.test/\xff",
            b"https://parcel.test/",
            b"https://content.parcel.test/",
            b"https://other.test/",
            b"https://x.falconer.test/",
            b"https://falconer.test:8443/",
            b"https://second.test/",
            b"http://falconer.test/",
            b"https://falconer.test@evil.test/",
            b"https://falconer.test.evil.test/",
            b"https://evil.test/https://falconer.test/",
            // The origin `Url` finds in these is the named app's.
            b"blob:https://falconer.test/0f8b6c1e-7a53-4d1e-9d3f-2b6a5c4e1f00",
            b"BLOB:https://falconer.test/",
        ] {
            elsewhere.push((
                format!("referer {}", String::from_utf8_lossy(other)),
                good.clone().with("referer", other),
            ));
        }
        for (what, request) in &elsewhere {
            let (answer, reason) = refused(&app, request).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{what}");
            assert_eq!(reason, "not a named app", "{what}");
        }

        // A document without an origin, inside the named app's page: Firefox
        // and WebKit send the app's Referer for it. Only `cross-site` gives
        // it away.
        let sandboxed = good.clone().with("sec-fetch-site", "cross-site");
        let (_, reason) = refused(&app, &sandboxed).await;
        assert_eq!(reason, "not a frame request");

        // Another credential, good at the API for this parcel, and no cookie.
        let token = cli_token(&app, &owner.person);
        let r = app
            .get(&format!("/api/v1/parcels/{id}"), Some(&token))
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        let bearer =
            Ask::frame(&format!("/embed/p/{id}")).and("authorization", format!("Bearer {token}"));
        let (_, reason) = refused(&app, &bearer).await;
        assert_eq!(reason, "signed out");

        // What does pass is as much a part of the rule. A `srcdoc` document of
        // the named app, a frame of its own whose sandbox keeps its origin,
        // and an <object> in WebKit all send exactly `good`.
        assert_eq!(ask(&app, &good).await.status, StatusCode::FOUND);
        for referer in [
            "https://falconer.test",
            "https://falconer.test/briefs/1?x=2",
            "https://FALCONER.test:443/",
            "https://second.test:8443/",
        ] {
            let request = good.clone().with("referer", referer);
            assert_eq!(
                ask(&app, &request).await.status,
                StatusCode::FOUND,
                "{referer}"
            );
        }
    }
}

/// `AUTH_MODE=dev` has one fixed user and no cookie: they too count only in a
/// named app's frame.
#[tokio::test]
async fn the_development_user_is_held_to_the_same_rule() {
    let apps = twice(|c| {
        c.auth_mode = parcel_server::config::AuthMode::Dev;
        c.embed_origins = vec![NAMED.into(), "http://localhost:5179".into()];
    });
    for (app, _dir) in apps.await {
        the_development_user(app).await;
    }
}

async fn the_development_user(app: TestApp) {
    let form = Form::new()
        .metadata(json!({"visibility": "private"}))
        .file("index.html", PAGE);
    let r = app.post_multipart("/api/v1/parcels", None, &form).await;
    let published: PublishResult = expect_json(r, StatusCode::CREATED).await;
    let good = Ask::frame(&format!("/embed/p/{}", published.parcel.id));
    let answer = ask(&app, &good).await;
    assert_eq!(opened(&app, answer.location()).0.scope, Scope::Owner);
    // An app in development may be at plain http.
    let http = good.clone().with("referer", "http://localhost:5179/x");
    assert_eq!(ask(&app, &http).await.status, StatusCode::FOUND);
    let (_, reason) = refused(&app, &good.with("sec-fetch-dest", "object")).await;
    assert_eq!(reason, "not a frame request");
}

/// One answer for one address, whatever the reason; and from an app that
/// isn't named, without a look at the database.
#[tokio::test]
async fn one_refusal_whatever_the_reason() {
    for (app, _dir) in both_apps().await {
        let owner = signed_in(&app, "owner").await;
        let stranger = signed_in(&app, "stranger").await;
        let private = publish(&app, &owner.person, "private").await;
        let public = publish(&app, &owner.person, "public").await;

        let address = Ask::frame(&format!("/embed/p/{private}/v/7?page=a%20b.html"));
        let bad = address.clone().cookie("__Host-parcel_session=x");
        let mut answers = Vec::new();
        for (request, reason) in [
            (address.clone(), "signed out"),
            (bad, "session not good"),
            (
                address.clone().cookie(&stranger.cookie),
                "no access or no such parcel",
            ),
            (
                address.clone().cookie(&owner.cookie),
                "no such version or page",
            ),
            (address.clone().without("referer"), "not a named app"),
            (
                address.clone().without("sec-fetch-mode"),
                "not a frame request",
            ),
        ] {
            let (answer, why) = refused(&app, &request).await;
            assert_eq!(why, reason);
            answers.push(answer);
        }
        let r = app
            .delete(
                &format!("/api/v1/parcels/{private}"),
                Some(&owner.person.token),
            )
            .await;
        expect_status(r, StatusCode::NO_CONTENT).await;
        let gone = address.clone().cookie(&owner.cookie);
        let (answer, why) = refused(&app, &gone).await;
        assert_eq!(why, "no access or no such parcel");
        answers.push(answer);
        assert_eq!(answers[0].status, StatusCode::NOT_FOUND);
        for answer in &answers {
            assert_eq!(answer, &answers[0]);
        }

        // A public parcel its owner asks for, from elsewhere.
        app.pool.close().await;
        let request = Ask::frame(&format!("/embed/p/{public}")).cookie(&owner.cookie);
        let foreign = request.clone().with("referer", "https://other.test/");
        let (answer, why) = refused(&app, &foreign).await;
        assert_eq!(why, "not a named app");
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        let there = answer.body.replace(&public, "ID");
        assert_eq!(
            there,
            answers[0]
                .body
                .replace(&format!("{private}/v/7?page=a%20b.html"), "ID")
        );
        // From the named app the closed database shows.
        for request in [request.clone(), request.without("cookie")] {
            let (failed, why) = refused(&app, &request).await;
            assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(why, "failed");
            assert_eq!(
                (&failed.headers, &failed.body),
                (&answer.headers, &answer.body)
            );
        }
    }
}

/// Exactly these headers, on each kind of answer.
#[tokio::test]
async fn every_answer_has_these_headers_and_no_others() {
    for (app, _dir) in both_apps().await {
        let owner = signed_in(&app, "owner").await;
        let id = publish(&app, &owner.person, "private").await;
        let path = format!("/embed/p/{id}");
        let shown = Ask::frame(&path).cookie(&owner.cookie);
        let html = ("content-type", "text/html; charset=utf-8");
        let mut answers = vec![
            ("302", ask(&app, &shown).await, vec![]),
            ("404", ask(&app, &Ask::frame(&path)).await, vec![html]),
            (
                "404 for a bad address",
                ask(&app, &Ask::frame("/embed")).await,
                vec![html],
            ),
        ];
        for method in [Method::HEAD, Method::POST, Method::OPTIONS] {
            let answer = ask(&app, &shown.clone().method(method.clone())).await;
            assert_eq!(answer.body.is_empty(), method == Method::HEAD);
            answers.push(("405", answer, vec![html, ("allow", "GET")]));
        }
        let huge = shown
            .clone()
            .method(Method::POST)
            .and("content-length", "999999999999");
        let text = ("content-type", "text/plain; charset=utf-8");
        answers.push(("413", ask(&app, &huge).await, vec![text]));
        app.pool.close().await;
        answers.push(("500", ask(&app, &shown).await, vec![html]));

        for (what, answer, more) in answers {
            assert_eq!(answer.status.as_str(), &what[..3], "{what}");
            let mut expected: BTreeMap<String, Vec<String>> = [
                ("content-security-policy", EMBED_POLICY),
                ("x-content-type-options", "nosniff"),
                ("referrer-policy", "no-referrer"),
                ("cache-control", "no-store"),
            ]
            .into_iter()
            .chain(more)
            .map(|(k, v)| (k.to_string(), vec![v.to_string()]))
            .collect();
            if answer.status == StatusCode::FOUND {
                expected.insert("location".into(), vec![answer.location().into()]);
            }
            let mut headers = answer.headers.clone();
            if let Some(length) = headers.remove("content-length") {
                if !answer.body.is_empty() {
                    assert_eq!(length, [answer.body.len().to_string()], "{what}");
                }
            }
            assert_eq!(headers, expected, "{what}");
        }
    }
}

/// The page's one link: the parcel in Parcel, or the front page for an
/// address that names none, and nothing else that came with the request.
#[tokio::test]
async fn the_refusal_links_to_the_parcel_and_echoes_nothing() {
    for (app, _dir) in both_apps().await {
        links_of_the_refusal(app).await;
    }
}

async fn links_of_the_refusal(app: TestApp) {
    let id = "abcdefghijkm";
    for (path, link) in [
        (format!("/p/{id}"), format!("/p/{id}")),
        (format!("/p/{id}/"), format!("/p/{id}")),
        (format!("/p/{id}/v/3?v=9"), format!("/p/{id}/v/3")),
        (
            format!("/p/{id}/v/3?page=a/b%20c.html&x=1"),
            format!("/p/{id}/v/3?page=a/b%20c.html"),
        ),
        ("/@Ada/Team/Plan".into(), "/@ada/team/plan".into()),
        (
            "/@ada/plan?page=x.html&v=3".into(),
            "/@ada/plan?v=3&amp;page=x.html".into(),
        ),
        // Hostile, one place at a time.
        ("/@ada/'x".into(), "/".into()),
        ("/@ada/%22%3E%3Cscript%3E".into(), "/".into()),
        (
            format!("/p/{id}?page=%22%3E%3Cscript%3Ealert(1)%3C/script%3E"),
            format!("/p/{id}?page=%22%3E%3Cscript%3Ealert%281%29%3C/script%3E"),
        ),
        (
            format!("/p/{id}?%22%3E%3Cscript%3E=evil"),
            format!("/p/{id}"),
        ),
        (format!("/p/{id}?x='evil"), format!("/p/{id}")),
        ("/@ada/plan?v='evil".into(), "/".into()),
    ] {
        let (answer, _) = refused(&app, &Ask::frame(&format!("/embed{path}"))).await;
        let anchor = format!(
            "<a href=\"https://parcel.test{link}\" target=\"_blank\" rel=\"noopener\">\
             Open it in Parcel</a>"
        );
        assert!(answer.body.contains(&anchor), "{path}: {}", answer.body);
        assert_eq!(answer.body.matches("<a ").count(), 1);
        assert_eq!(answer.body.matches("href=").count(), 1);
        for bad in ["<script", "evil", "'x"] {
            assert!(!answer.body.contains(bad), "{path}: {}", answer.body);
        }
        assert!(answer
            .body
            .contains("This parcel can't be shown here. Signing in to Parcel may help."));
    }
}

/// Looking at a parcel in a frame writes nothing, and its link, which opens
/// the parcel to whoever has it, is in no log line however much is logged.
#[tokio::test]
async fn a_frame_writes_nothing_and_logs_no_link() {
    for (app, _dir) in both_apps().await {
        what_a_frame_leaves_behind(app).await;
    }
}

async fn what_a_frame_leaves_behind(app: TestApp) {
    let owner = signed_in(&app, "owner").await;
    let id = publish(&app, &owner.person, "private").await;
    let request = Ask::frame(&format!("/embed/p/{id}")).cookie(&owner.cookie);
    let before = rows(&app).await;
    let (answer, log) = ask_logged(&app, &request).await;
    let (_, more) = refused(&app, &request.clone().without("cookie")).await;
    assert_eq!(more, "signed out");
    assert_eq!(rows(&app).await, before);

    assert!(log.contains(&format!("/embed/p/{id}")), "the access line");
    let link = url::Url::parse(answer.location()).unwrap();
    let token = link.path().split('/').nth(2).unwrap();
    assert!(token.len() > 40);
    let sealed = owner.cookie.split_once('=').unwrap().1;
    for secret in [token, token.split('.').next().unwrap(), sealed] {
        assert!(!log.contains(secret), "a secret in the log");
    }
    // Nor would it be if somebody logged the headers of the answer.
    let response = app.send(request.request(Body::empty())).await;
    let location = &response.headers()[header::LOCATION];
    assert!(location.is_sensitive());
    assert_eq!(format!("{location:?}"), "Sensitive");
    assert!(!format!("{:?}", response.headers()).contains("/v/"));
}

/// The embed address takes a body of the size the app takes, and no more: the
/// app's cap follows its setting, and this one follows it.
#[tokio::test]
async fn the_body_cap_is_the_apps_own() {
    let apps = twice(|c| {
        c.embed_origins = vec![NAMED.into(), SECOND.into()];
        c.limits.max_upload_bytes = 3_000_000;
    });
    for (app, _dir) in apps.await {
        for (length, over) in [
            (3_000_000 + 1024 * 1024, false),
            (3_000_001 + 1024 * 1024, true),
        ] {
            for path in ["/embed/p/abcdefghijkm", "/health/live"] {
                let request = Ask::frame(path)
                    .method(Method::POST)
                    .and("content-length", length.to_string());
                let expected = if over {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::METHOD_NOT_ALLOWED
                };
                let answer = ask(&app, &request).await;
                assert_eq!(answer.status, expected, "{path}, {length} bytes");
            }
        }
    }
}

/// What taking an app off the list reaches: every answer from then on. A link
/// it was given goes on answering its own requests.
#[tokio::test]
async fn taking_an_app_off_the_list_ends_new_links_and_its_frames() {
    for (app, _dir) in both_apps().await {
        an_app_taken_off(app).await;
    }
}

async fn an_app_taken_off(app: TestApp) {
    let owner = signed_in(&app, "owner").await;
    let id = publish(&app, &owner.person, "private").await;
    let request = Ask::frame(&format!("/embed/p/{id}")).cookie(&owner.cookie);
    let link = ask(&app, &request).await.location().to_string();
    let page = app.get_content(&link, &[]).await;
    assert!(policy(page.headers())[0].contains(NAMED));
    let etag = page.headers()[header::ETAG].to_str().unwrap().to_string();

    let state = parcel_server::state::AppState::with_parts(
        parcel_server::config::Config {
            embed_origins: vec![SECOND.into()],
            ..app.state.config.as_ref().clone()
        },
        app.pool.clone(),
        reqwest::Client::new(),
        app.blobs.clone(),
    );
    let app = TestApp {
        router: parcel_server::http::server::build_app(state.clone()),
        state,
        ..app
    };
    let (_, reason) = refused(&app, &request).await;
    assert_eq!(reason, "not a named app");
    let not_modified = app.get_content(&link, &[("if-none-match", &etag)]).await;
    assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
    let expected = format!("{POLICY_OFF} {SECOND}");
    assert_eq!(policy(not_modified.headers()), [expected.as_str()]);
    let page = app.get_content(&link, &[]).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(policy(page.headers()), [expected.as_str()]);
}
