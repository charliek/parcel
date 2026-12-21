//! `GET /version`: which build is running. Plain axum like the health probes
//! (never in the OpenAPI document), public, and app host only: host dispatch
//! keeps it off the content host.

use axum::http::header::{HeaderValue, CACHE_CONTROL};
use axum::http::HeaderName;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/version", get(version))
}

/// Values are baked in by `build.rs`. `no-store`: a deploy must never be
/// masked by a cached answer.
async fn version() -> ([(HeaderName, HeaderValue); 1], Json<Value>) {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(json!({
            "name": "parcel",
            "version": env!("PARCEL_VERSION"),
            "commit": env!("PARCEL_COMMIT"),
        })),
    )
}
