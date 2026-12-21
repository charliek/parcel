//! `GET /version`: public build identity on the app host only (invariant 2:
//! the content host serves no routes of the app's).

mod common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::*;
use serde_json::Value;

#[tokio::test]
async fn app_host_reports_the_build_without_credentials() {
    let app = TestApp::new().await;
    let request = Request::builder()
        .method(Method::GET)
        .uri("/version")
        .header(header::HOST, "parcel.test")
        .body(Body::empty())
        .unwrap();
    let response = app.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body: Value = json(response).await;
    assert_eq!(body["name"], "parcel");
    assert!(!body["version"].as_str().unwrap().is_empty());
    assert!(!body["commit"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn content_host_does_not_serve_it() {
    let app = TestApp::new().await;
    let response = app.content_request(Method::GET, "/version", None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let bytes = body_bytes(response).await;
    assert!(!String::from_utf8_lossy(&bytes).contains("\"name\""));
}
