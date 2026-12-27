//! The frame rule is for one route. Every other route of the app host gets
//! here exactly what is right for `/embed/…` (a person's good session cookie
//! and the four headers a named app's frame sends) and answers as it would
//! without it. Each route is in one of the lists below; a new one belongs in
//! the list that says what it does with a session.

mod common;

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Method, StatusCode};
use common::frame::*;
use common::*;
use parcel_server::config::McpConfig;
use parcel_types::{DeviceStartResponse, PublishResult};
use serde_json::{json, Value};

struct World {
    app: TestApp,
    /// The built web app's folder, in the server that has one.
    web_app: Option<tempfile::TempDir>,
    cookie: String,
    owner: Person,
}

/// A server with everything on that adds routes (named apps and the MCP
/// server), without a built web app and with one.
async fn worlds() -> Vec<World> {
    let apps = twice(|c| {
        c.embed_origins = vec![NAMED.into()];
        let issuer = c.providers[0].issuer.clone();
        c.mcp = Some(McpConfig {
            provider: PROVIDER.into(),
            jwks_url: format!("{issuer}/jwks.json"),
            issuer,
        });
    })
    .await;
    let mut worlds = Vec::new();
    for (app, web_app) in apps {
        let owner = person("owner");
        let who = owner.token.strip_prefix("test-user:").unwrap();
        let (sub, email) = who.split_once(':').unwrap();
        let cookie = app.session_cookie(sub, email).await;
        worlds.push(World {
            app,
            web_app,
            cookie,
            owner,
        });
    }
    worlds
}

type Upload = Option<(String, Vec<u8>)>;

/// One use of a documented route.
struct Use {
    method: Method,
    /// As the API description writes it.
    route: &'static str,
    path: String,
    /// Its type and bytes.
    body: Upload,
    /// What nobody gets.
    nobody: u16,
    /// What the owner gets in Parcel's own web app.
    owner: u16,
}

impl Use {
    /// The same request from three places. `cookie: None` is nobody.
    fn ask(&self, frame: bool, cookie: Option<&str>) -> axum::http::Request<Body> {
        let mut ask = if frame {
            Ask::frame(&self.path)
        } else {
            Ask::plain(&self.path).and("sec-fetch-site", "same-origin")
        }
        .method(self.method.clone());
        if self.method != Method::GET {
            ask = ask.and("origin", APP_ORIGIN);
        }
        if let Some(cookie) = cookie {
            ask = ask.cookie(cookie);
        }
        let mut body = Body::empty();
        if let Some((kind, bytes)) = &self.body {
            ask = ask.and("content-type", kind);
            body = Body::from(bytes.clone());
        }
        ask.request(body)
    }
}

fn uses(id: &str, token: &str, codes: &[DeviceStartResponse; 2]) -> Vec<Use> {
    let json = |v: Value| Some(("application/json".to_string(), v.to_string().into_bytes()));
    let form = |metadata: Value| {
        let form = Form::new().metadata(metadata).file("index.html", PAGE);
        Some(form.encode())
    };
    let friend = "friend@example.com";
    let p = format!("/api/v1/parcels/{id}");
    let (first, second) = (&codes[0].user_code, &codes[1].user_code);
    let handle = format!("h{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    // In an order in which each finds what it needs, deletions last.
    #[rustfmt::skip]
    let list: Vec<(&str, &'static str, String, Upload, u16, u16)> = vec![
        ("GET", "/api/v1/info", "/api/v1/info".into(), None, 200, 200),
        ("GET", "/api/v1/me", "/api/v1/me".into(), None, 401, 200),
        ("PATCH", "/api/v1/me", "/api/v1/me".into(), json(json!({ "handle": handle })), 401, 200),
        ("GET", "/api/v1/parcels", "/api/v1/parcels".into(), None, 401, 200),
        ("POST", "/api/v1/parcels", "/api/v1/parcels".into(), form(json!({"title": "New"})), 401, 201),
        ("PATCH", "/api/v1/parcels/{id}", p.clone(), json(json!({"title": "T", "slug": "plan", "tags": ["one"]})), 401, 200),
        ("GET", "/api/v1/parcels/by-slug", format!("/api/v1/parcels/by-slug?handle={handle}&slug=plan"), None, 404, 200),
        ("GET", "/api/v1/parcels/{id}", p.clone(), None, 404, 200),
        ("GET", "/api/v1/parcels/{id}/view", format!("{p}/view"), None, 404, 200),
        ("GET", "/api/v1/parcels/{id}/activity", format!("{p}/activity"), None, 404, 200),
        ("GET", "/api/v1/parcels/{id}/comments", format!("{p}/comments"), None, 404, 200),
        ("POST", "/api/v1/parcels/{id}/comments", format!("{p}/comments"), json(json!({"body": "Hi"})), 401, 201),
        ("PATCH", "/api/v1/parcels/{id}/comments/{number}", format!("{p}/comments/1"), json(json!({"resolved": true})), 401, 200),
        ("DELETE", "/api/v1/parcels/{id}/comments/{number}", format!("{p}/comments/1"), None, 401, 204),
        ("GET", "/api/v1/parcels/{id}/data", format!("{p}/data"), None, 404, 200),
        ("PUT", "/api/v1/parcels/{id}/data/{collection}/{key}", format!("{p}/data/votes/a"), json(json!({"n": 2})), 401, 200),
        ("PATCH", "/api/v1/parcels/{id}/data/{collection}/{key}", format!("{p}/data/votes/a"), json(json!({"n": 3})), 401, 200),
        ("GET", "/api/v1/parcels/{id}/data/{collection}", format!("{p}/data/votes"), None, 404, 200),
        ("GET", "/api/v1/parcels/{id}/data/{collection}/{key}", format!("{p}/data/votes/a"), None, 404, 200),
        ("DELETE", "/api/v1/parcels/{id}/data/{collection}/{key}", format!("{p}/data/votes/a"), None, 401, 204),
        ("DELETE", "/api/v1/parcels/{id}/data/{collection}", format!("{p}/data/votes"), None, 401, 204),
        ("PUT", "/api/v1/parcels/{id}/shares/{email}", format!("{p}/shares/{friend}"), json(json!({"role": "viewer"})), 401, 200),
        ("GET", "/api/v1/parcels/{id}/shares", format!("{p}/shares"), None, 401, 200),
        ("DELETE", "/api/v1/parcels/{id}/shares/{email}", format!("{p}/shares/{friend}"), None, 401, 204),
        ("GET", "/api/v1/shared", "/api/v1/shared".into(), None, 401, 200),
        ("GET", "/api/v1/tags", "/api/v1/tags".into(), None, 401, 200),
        ("POST", "/api/v1/tags/rename", "/api/v1/tags/rename".into(), json(json!({"from": "one", "to": "two"})), 401, 200),
        ("POST", "/api/v1/tags/delete", "/api/v1/tags/delete".into(), json(json!({"tag": "two"})), 401, 200),
        ("GET", "/api/v1/parcels/{id}/versions", format!("{p}/versions"), None, 404, 200),
        ("POST", "/api/v1/parcels/{id}/versions", format!("{p}/versions"), form(json!({"label": "two"})), 401, 201),
        ("GET", "/api/v1/parcels/{id}/versions/{version}", format!("{p}/versions/1"), None, 404, 200),
        ("POST", "/api/v1/parcels/{id}/versions/{version}/restore", format!("{p}/versions/1/restore"), None, 401, 201),
        ("GET", "/api/v1/parcels/{id}/versions/{version}/files/{path}", format!("{p}/versions/1/files/index.html"), None, 404, 200),
        ("GET", "/api/v1/tokens", "/api/v1/tokens".into(), None, 401, 200),
        ("POST", "/api/v1/tokens", "/api/v1/tokens".into(), json(json!({"name": "t"})), 401, 201),
        // A session has no token of its own to end: past the sign-in, all the same.
        ("DELETE", "/api/v1/tokens/current", "/api/v1/tokens/current".into(), None, 401, 400),
        ("DELETE", "/api/v1/tokens/{id}", format!("/api/v1/tokens/{token}"), None, 401, 204),
        ("GET", "/api/v1/cli/device/{user_code}", format!("/api/v1/cli/device/{first}"), None, 401, 200),
        ("POST", "/api/v1/cli/device/{user_code}/approve", format!("/api/v1/cli/device/{first}/approve"), None, 401, 204),
        ("POST", "/api/v1/cli/device/{user_code}/deny", format!("/api/v1/cli/device/{second}/deny"), None, 401, 204),
        ("DELETE", "/api/v1/parcels/{id}", p.clone(), None, 401, 204),
    ];
    list.into_iter()
        .map(|(method, route, path, body, nobody, owner)| Use {
            method: method.parse().unwrap(),
            route,
            path,
            body,
            nobody,
            owner,
        })
        .collect()
}

/// Two routes that write for anybody: they never look at a session.
const FOR_ANYBODY: [(&str, &str); 2] = [
    ("POST", "/api/v1/cli/device"),
    ("POST", "/api/v1/cli/device/token"),
];

async fn device_code(app: &TestApp) -> DeviceStartResponse {
    let body = json!({"client_name": "t"});
    let r = app.post_json("/api/v1/cli/device", None, &body).await;
    expect_json(r, StatusCode::OK).await
}

/// Every documented route: in a frame the session is nobody's, and nothing is
/// written. The control is the same request from Parcel's own page, which does
/// its work.
#[tokio::test]
async fn no_api_route_takes_the_session_in_a_frame() {
    for w in worlds().await {
        api_routes_in_a_frame(w).await;
    }
}

async fn api_routes_in_a_frame(w: World) {
    let form = Form::new()
        .metadata(json!({"visibility": "private"}))
        .file("index.html", PAGE);
    let r = w
        .app
        .post_multipart("/api/v1/parcels", Some(&w.owner.token), &form)
        .await;
    let made: PublishResult = expect_json(r, StatusCode::CREATED).await;
    let codes = [device_code(&w.app).await, device_code(&w.app).await];
    let r = w
        .app
        .post_json(
            "/api/v1/tokens",
            Some(&w.owner.token),
            &json!({"name": "old"}),
        )
        .await;
    let token: parcel_types::CreatedToken = expect_json(r, StatusCode::CREATED).await;
    let uses = uses(&made.parcel.id, &token.token.id, &codes);

    let listed: BTreeSet<(String, String)> = uses
        .iter()
        .map(|u| (u.method.to_string(), u.route.to_string()))
        .chain(FOR_ANYBODY.map(|(m, r)| (m.to_string(), r.to_string())))
        .collect();
    let documented: BTreeSet<(String, String)> =
        stridelabs_http::openapi::documented_pairs(&parcel_server::openapi::spec())
            .into_iter()
            .map(|(m, p)| (m.to_string(), p.to_string()))
            .collect();
    assert_eq!(listed, documented, "every route has a place in the list");

    let before = rows(&w.app).await;
    for u in &uses {
        let what = format!("{} {}", u.method, u.path);
        let framed = Answer::of(w.app.send(u.ask(true, Some(&w.cookie))).await).await;
        let nobody = Answer::of(w.app.send(u.ask(true, None)).await).await;
        assert_eq!(framed.status.as_u16(), u.nobody, "{what}: {}", framed.body);
        assert_eq!(framed, nobody, "{what}");
        assert!(framed.header("set-cookie").is_none(), "{what}");
    }
    assert_eq!(rows(&w.app).await, before, "nothing was written");

    for u in &uses {
        let r = Answer::of(w.app.send(u.ask(false, Some(&w.cookie))).await).await;
        let what = format!("{} {}", u.method, u.path);
        assert_eq!(r.status.as_u16(), u.owner, "{what}: {}", r.body);
    }

    // Those for anybody work the same with the cookie and without.
    for cookie in [None, Some(w.cookie.as_str())] {
        let ask = |path: &str, body: Value| {
            let mut ask = Ask::frame(path)
                .method(Method::POST)
                .and("origin", APP_ORIGIN)
                .and("content-type", "application/json");
            if let Some(cookie) = cookie {
                ask = ask.cookie(cookie);
            }
            ask.request(Body::from(body.to_string()))
        };
        let r = w
            .app
            .send(ask("/api/v1/cli/device", json!({"client_name": "t"})))
            .await;
        assert!(r.headers().get("set-cookie").is_none());
        let started: DeviceStartResponse = expect_json(r, StatusCode::OK).await;
        let body = json!({"device_code": started.device_code});
        let r = w.app.send(ask("/api/v1/cli/device/token", body)).await;
        let polled: Value = expect_json(r, StatusCode::OK).await;
        assert_eq!(polled["status"], "pending");
    }
}

/// The names of the cookies an answer sets.
fn cookies_set(answer: &Answer) -> Vec<&str> {
    answer
        .headers
        .get("set-cookie")
        .into_iter()
        .flatten()
        .map(|c| c.split('=').next().unwrap())
        .collect()
}

/// Signing in and out from a frame: as without the session, but for signing
/// out with the app's own `Origin`, which reads the session by itself.
#[tokio::test]
async fn signing_in_and_out_from_a_frame() {
    for w in worlds().await {
        sign_in_and_out(w).await;
    }
}

async fn sign_in_and_out(w: World) {
    let framed = |path: &str| Ask::frame(path).cookie(&w.cookie);
    for (path, status, set) in [
        ("/auth/login", 303, &["__Host-parcel_login"][..]),
        ("/auth/callback", 303, &["__Host-parcel_login"]),
        ("/auth/callback/test", 303, &["__Host-parcel_login"]),
    ] {
        let mut with = ask(&w.app, &framed(path)).await;
        let mut without = ask(&w.app, &framed(path).without("cookie")).await;
        for answer in [&mut with, &mut without] {
            assert_eq!(answer.status.as_u16(), status, "{path}: {}", answer.body);
            assert_eq!(cookies_set(answer), set, "{path}");
            // Each sign-in has a state, a nonce and a verifier of its own.
            answer.headers.remove("set-cookie");
            let to = answer.location().split('?').next().unwrap().to_string();
            answer.headers.insert("location".into(), vec![to]);
        }
        assert_eq!(with, without, "{path}");
    }

    let epoch = || async {
        sqlx::query_scalar::<_, i32>("SELECT session_epoch::int FROM users WHERE email = $1")
            .bind(&w.owner.email)
            .fetch_one(&w.app.pool)
            .await
            .unwrap()
    };
    let before = epoch().await;
    let out = framed("/auth/logout?everywhere=true").method(Method::POST);
    for foreign in [out.clone(), out.clone().and("origin", NAMED)] {
        let r = ask(&w.app, &foreign).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert!(cookies_set(&r).is_empty());
        assert_eq!(epoch().await, before);
    }
    let r = ask(&w.app, &out.and("origin", APP_ORIGIN)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(cookies_set(&r).contains(&"__Host-parcel_session"));
    assert_eq!(epoch().await, before + 1);
}

/// Everything else on the app host doesn't look at a session at all. The first
/// column is the pattern a `.route(..)` in `src/http/` has, or who adds it.
const NO_SESSION: [(&str, &str, &str); 14] = [
    ("/health/live", "GET", "/health/live"),
    ("/health/ready", "GET", "/health/ready"),
    ("/version", "GET", "/version"),
    ("/openapi.json", "GET", "/openapi.json"),
    ("the API description's page", "GET", "/docs"),
    ("the API description's page", "GET", "/docs/"),
    ("the API description's page", "GET", "/docs/openapi.json"),
    ("/api/{*rest}", "GET", "/api/v1/nothing"),
    ("a static file", "GET", "/robots.txt"),
    ("the web app's shell", "GET", "/p/abcdefghijkm"),
    ("MCP", "GET", "/mcp"),
    ("MCP", "POST", "/mcp"),
    ("MCP", "GET", "/.well-known/oauth-protected-resource"),
    ("MCP", "GET", "/.well-known/oauth-protected-resource/mcp"),
];

const SIGN_IN_AND_OUT: [&str; 4] = [
    "/auth/login",
    "/auth/callback",
    "/auth/callback/{provider}",
    "/auth/logout",
];

#[tokio::test]
async fn the_rest_never_looks_at_a_session() {
    for w in worlds().await {
        the_rest(w).await;
    }
}

async fn the_rest(w: World) {
    for (_, method, path) in NO_SESSION {
        let framed = Ask::frame(path).method(method.parse().unwrap());
        let nobody = ask(&w.app, &framed).await;
        let with = ask(&w.app, &framed.cookie(&w.cookie)).await;
        assert_eq!(with, nobody, "{method} {path}");
        assert!(cookies_set(&with).is_empty(), "{method} {path}");
        // The list means what it says: the shell is no answer for a route,
        // and without a web app what that would have served is nothing.
        let from_web_app = match path {
            "/robots.txt" => Some("robots"),
            "/p/abcdefghijkm" => Some(SHELL),
            _ => None,
        };
        match (from_web_app, w.web_app.is_some()) {
            (Some(body), true) => assert_eq!(with.body, body, "{path}"),
            (Some(_), false) => {
                assert_eq!(with.status, StatusCode::NOT_FOUND, "{path}");
                let error: Value = serde_json::from_str(&with.body).unwrap();
                assert_eq!(error["error"]["message"], "not found", "{path}");
            }
            (None, _) => assert_ne!(with.body, SHELL, "{method} {path}"),
        }
    }
    // The exception, for comparison.
    let form = Form::new()
        .metadata(json!({"visibility": "private"}))
        .file("index.html", PAGE);
    let r = w
        .app
        .post_multipart("/api/v1/parcels", Some(&w.owner.token), &form)
        .await;
    let made: PublishResult = expect_json(r, StatusCode::CREATED).await;
    for (path, with, without) in [
        (format!("/embed/p/{}", made.parcel.id), 302, 404),
        ("/embed".into(), 404, 404),
        ("/embed/".into(), 404, 404),
    ] {
        let a = ask(&w.app, &Ask::frame(&path).cookie(&w.cookie)).await;
        let b = ask(&w.app, &Ask::frame(&path)).await;
        assert_eq!((a.status.as_u16(), b.status.as_u16()), (with, without));
        assert!(cookies_set(&a).is_empty() && cookies_set(&b).is_empty());
    }
}

/// Only the web app's own answers have a `Cross-Origin-Opener-Policy`
/// (`spa.rs` says which and what). No route has it, nor what is refused before
/// a route is looked for, nor the embed address: its pages have a `sandbox`
/// policy, and by the HTML standard such a page doesn't load with it in a tab
/// of its own.
#[tokio::test]
async fn no_route_has_an_opener_policy() {
    for w in worlds().await {
        opener_policies(w).await;
    }
}

async fn opener_policies(w: World) {
    let form = Form::new()
        .metadata(json!({"visibility": "private"}))
        .file("index.html", PAGE);
    let r = w
        .app
        .post_multipart("/api/v1/parcels", Some(&w.owner.token), &form)
        .await;
    let made: PublishResult = expect_json(r, StatusCode::CREATED).await;
    let id = made.parcel.id;
    let (get, post) = (Method::GET, Method::POST);
    let mut asked: Vec<(Method, String, u16)> = [
        ("/api/v1/me".to_string(), 200),
        (format!("/api/v1/parcels/{id}/view"), 200),
        // The file as a download.
        (
            format!("/api/v1/parcels/{id}/versions/1/files/index.html"),
            200,
        ),
        ("/api/v1/parcels/nothing".into(), 404),
        ("/auth/login".into(), 303),
        // A failed one.
        ("/auth/callback".into(), 303),
        ("/auth/callback/test".into(), 303),
        (format!("/embed/p/{id}"), 302),
        ("/embed/p/nothing".into(), 404),
        ("/embed".into(), 404),
    ]
    .into_iter()
    .map(|(path, status)| (get.clone(), path, status))
    .collect();
    asked.push((post.clone(), format!("/embed/p/{id}"), 405));
    asked.push((post.clone(), "/auth/logout".into(), 403));
    let header = "cross-origin-opener-policy";
    for (method, path, status) in asked {
        let request = if path.starts_with("/embed") {
            Ask::frame(&path)
        } else {
            Ask::plain(&path).and("sec-fetch-site", "same-origin")
        };
        let request = request.cookie(&w.cookie).method(method);
        let answer = ask(&w.app, &request).await;
        assert_eq!(answer.status.as_u16(), status, "{path}: {}", answer.body);
        assert_eq!(answer.header(header), None, "{path}");
    }
    for (what, method, path) in NO_SESSION {
        let request = Ask::plain(path).method(method.parse().unwrap());
        let answer = ask(&w.app, &request).await;
        let from_web_app = matches!(what, "a static file" | "the web app's shell");
        let expected = (from_web_app && w.web_app.is_some()).then_some("same-origin-allow-popups");
        assert_eq!(answer.header(header), expected, "{method} {path}");
    }
    // The body limit answers before anything looks at the address.
    let huge = Ask::plain("/")
        .method(post)
        .and("content-length", "999999999999");
    let answer = ask(&w.app, &huge).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(answer.header(header), None);
}

/// Every `.route("…")` written in `src/http/` has a place above. A partial
/// inventory: it can't see what a library or another module adds (MCP, the
/// API description's page, the fallback), which are asked by name.
#[test]
fn every_written_route_is_in_a_list() {
    let known: BTreeSet<&str> = NO_SESSION
        .iter()
        .map(|(pattern, _, _)| *pattern)
        .chain(SIGN_IN_AND_OUT)
        .chain(["/embed", "/embed/"])
        .collect();
    let mut found = BTreeSet::new();
    for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/http")).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        // Up to the tests, which may build routers of their own.
        let text = text.split("#[cfg(test)]").next().unwrap();
        for rest in text.split(".route(").skip(1) {
            if let Some(literal) = rest.trim_start().strip_prefix('"') {
                found.insert(literal.split('"').next().unwrap().to_string());
            }
        }
    }
    assert!(found.len() >= 11, "{found:?}");
    for route in &found {
        assert!(known.contains(route.as_str()), "{route} is in no list");
    }
}
