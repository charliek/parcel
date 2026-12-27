//! Requests as another app's page makes them for a frame
//! (`PARCEL_EMBED_ORIGINS`), and what the server logged about them.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, Request, Response, StatusCode};
use parcel_server::config::Config;

use super::*;

/// The app the operator names, and a second one.
pub const NAMED: &str = "https://falconer.test";
pub const SECOND: &str = "https://second.test:8443";

/// The body of the shell in [`twice`].
pub const SHELL: &str = "<!doctype html>shell";

/// The same server twice: without a web app, where a path no route has is a
/// JSON 404, and with one (the folder is there), whose shell answers it.
pub async fn twice(change: impl Fn(&mut Config)) -> Vec<(TestApp, Option<tempfile::TempDir>)> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), SHELL).unwrap();
    std::fs::write(dir.path().join("robots.txt"), "robots").unwrap();
    let path = dir.path().to_str().unwrap().to_string();
    let without = TestApp::with_config(&change).await;
    let with = TestApp::with_config(|c| {
        change(c);
        c.static_dir = Some(path);
    })
    .await;
    vec![(without, None), (with, Some(dir))]
}

/// What a browser sends with a frame's navigation from a page of [`NAMED`],
/// on the same site as Parcel, with `referrerpolicy="origin"`.
pub const FRAME: [(&str, &str); 4] = [
    ("referer", "https://falconer.test/"),
    ("sec-fetch-site", "same-site"),
    ("sec-fetch-mode", "navigate"),
    ("sec-fetch-dest", "iframe"),
];

/// One request, built header by header so that a test can spoil exactly one.
#[derive(Clone)]
pub struct Ask {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(String, HeaderValue)>,
}

impl Ask {
    /// The request a named app's frame makes for `path`.
    pub fn frame(path: &str) -> Self {
        FRAME
            .iter()
            .fold(Self::plain(path), |ask, (k, v)| ask.and(k, v))
    }

    /// A `GET` with a `Host` and nothing else.
    pub fn plain(path: &str) -> Self {
        Ask {
            method: Method::GET,
            path: path.into(),
            headers: Vec::new(),
        }
        .and("host", "parcel.test")
    }

    pub fn method(mut self, method: Method) -> Self {
        self.method = method;
        self
    }

    pub fn cookie(self, cookie: &str) -> Self {
        self.and("cookie", cookie)
    }

    /// One more header, beside any of that name.
    pub fn and(mut self, name: &str, value: impl AsRef<[u8]>) -> Self {
        let value = HeaderValue::from_bytes(value.as_ref()).unwrap();
        self.headers.push((name.into(), value));
        self
    }

    pub fn without(mut self, name: &str) -> Self {
        self.headers.retain(|(k, _)| k != name);
        self
    }

    pub fn with(self, name: &str, value: impl AsRef<[u8]>) -> Self {
        self.without(name).and(name, value)
    }

    pub fn request(&self, body: Body) -> Request<Body> {
        let mut request = Request::builder()
            .method(self.method.clone())
            .uri(&self.path)
            .body(body)
            .unwrap();
        for (k, v) in &self.headers {
            let name: header::HeaderName = k.parse().unwrap();
            request.headers_mut().append(name, v.clone());
        }
        request
    }
}

/// An answer taken apart, so that two can be compared whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: StatusCode,
    /// Every header but the request id, which differs each time.
    pub headers: BTreeMap<String, Vec<String>>,
    pub body: String,
}

impl Answer {
    pub async fn of(response: Response<Body>) -> Self {
        let mut headers: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, v) in response.headers() {
            let v = String::from_utf8_lossy(v.as_bytes()).into_owned();
            headers.entry(k.to_string()).or_default().push(v);
        }
        assert!(headers.remove("x-request-id").is_some(), "a request id");
        Answer {
            status: response.status(),
            headers,
            body: String::from_utf8_lossy(&body_bytes(response).await).into_owned(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v[0].as_str())
    }

    pub fn location(&self) -> &str {
        self.header("location").expect("a Location")
    }
}

/// Send it, with everything that was logged meanwhile.
pub async fn ask_logged(app: &TestApp, ask: &Ask) -> (Answer, String) {
    let log = Captured::default();
    let guard = log.install();
    let answer = Answer::of(app.send(ask.request(Body::empty())).await).await;
    drop(guard);
    (answer, log.text())
}

pub async fn ask(app: &TestApp, ask: &Ask) -> Answer {
    Answer::of(app.send(ask.request(Body::empty())).await).await
}

/// Send it and expect no parcel: the answer, and the reason that was logged.
pub async fn refused(app: &TestApp, ask: &Ask) -> (Answer, String) {
    let (answer, log) = ask_logged(app, ask).await;
    assert!(answer.header("location").is_none(), "{}", ask.path);
    let reasons: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("parcel not shown in a frame"))
        .filter_map(|l| l.split_once("reason=\"")?.1.split('"').next())
        .collect();
    assert_eq!(reasons.len(), 1, "one reason for {}: {log}", ask.path);
    (answer, reasons[0].to_string())
}

/// A digest of every row of every table, to see that nothing was written.
pub async fn rows(app: &TestApp) -> BTreeMap<String, String> {
    // What a publish still writes after its answer isn't the test's doing.
    parcel_server::search::wait_for_index_tasks(&app.state).await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'",
    )
    .fetch_all(&app.pool)
    .await
    .unwrap();
    assert!(tables.len() > 10, "{tables:?}");
    let mut digests = BTreeMap::new();
    for table in tables {
        let digest: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) || ':' || md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), ''))
             FROM {table} t"
        )))
        .fetch_one(&app.pool)
        .await
        .unwrap();
        digests.insert(table, digest);
    }
    digests
}
