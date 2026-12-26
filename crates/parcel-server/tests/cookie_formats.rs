//! The cookies' formats, held to ones that parcel v2026.12.25 made
//! (`fixtures/before_stridelabs_login.json`). Two builds serve side by side
//! during a rollout, and a rollback goes back one: a session must be the same
//! bytes to both, and a sign-in begun on either must finish on the other.
//!
//! If one of these fails, the change signs people out: don't change the
//! fixture.

mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::sign_in::*;
use common::*;
use parcel_server::auth::cookie::{self, Session};
use parcel_server::config::Config;
use serde_json::{json, Value};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/before_stridelabs_login.json")).unwrap()
}

fn signing_key(fixture: &Value) -> Vec<u8> {
    fixture["signing_key"].as_str().unwrap().into()
}

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

#[test]
fn a_session_is_the_same_bytes_as_before() {
    let fixture = fixture();
    let config = Config {
        content_signing_key: signing_key(&fixture),
        ..Config::default()
    };
    let session: Session = serde_json::from_value(fixture["session"]["value"].clone()).unwrap();
    let sealed = fixture["session"]["cookie"].as_str().unwrap();
    assert_eq!(cookie::seal_session(&config, &session), sealed);
    assert_eq!(cookie::open_session(&config, sealed, now()), Some(session));
}

/// The frozen copy of the earlier format is itself held to the fixture, or
/// the tests that use it would mean nothing.
#[test]
fn the_copy_of_the_earlier_sign_in_cookie_is_true() {
    let fixture = fixture();
    let key = signing_key(&fixture);
    let tx: EarlierLoginTx = serde_json::from_value(fixture["sign_in"]["value"].clone()).unwrap();
    let sealed = fixture["sign_in"]["cookie"].as_str().unwrap();
    assert_eq!(tx.seal(&key), sealed);
    assert_eq!(EarlierLoginTx::open(&key, sealed, now()), Some(tx));
}

/// Rolled out in the middle of a sign-in: begun before, finished here.
#[tokio::test]
async fn a_sign_in_begun_before_finishes_here() {
    let fixture = fixture();
    let app = TestApp::with_config(|c| c.content_signing_key = signing_key(&fixture)).await;
    let tx: EarlierLoginTx = serde_json::from_value(fixture["sign_in"]["value"].clone()).unwrap();
    let mut login = tx.clone().into_login(&app, "/auth/callback");
    let sealed = fixture["sign_in"]["cookie"].as_str().unwrap();
    login.cookie = format!("__Host-parcel_login={sealed}");
    mount_token(
        &app.idp,
        &id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({})),
    )
    .await;
    let r = callback(&app, &login, &format!("?code=c0de&state={}", login.state)).await;
    assert_eq!(location(&r), "/p/abc?v=2#x");
    let session = cookie_named(&r, "__Host-parcel_session").expect("signed in");
    expect_status(me(&app, &session).await, StatusCode::OK).await;
    // With the verifier the earlier build sent the challenge of.
    let requests = app.idp.received_requests().await.unwrap();
    let exchange = requests.iter().find(|r| r.url.path() == "/token").unwrap();
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&exchange.body)
        .into_owned()
        .collect();
    assert_eq!(form["code_verifier"], tx.verifier);
}

/// Rolled back in the middle of a sign-in: begun here, finished before.
#[tokio::test]
async fn the_earlier_build_opens_a_sign_in_begun_here() {
    let app = TestApp::new().await;
    let login = start_login(&app, "?return_to=%2Fp%2Fabc%3Fv%3D2%23x").await;
    let (_, sealed) = login.cookie.split_once('=').unwrap();
    let key = &app.state.config.content_signing_key;
    let tx = EarlierLoginTx::open(key, sealed, now()).expect("the earlier build opens it");
    assert_eq!(tx.provider, PROVIDER);
    assert_eq!(tx.return_to, "/p/abc?v=2#x");
    assert_eq!((&tx.state, &tx.nonce), (&login.state, &login.nonce));
    assert_eq!(challenge(&tx.verifier), login.challenge);
    let left = tx.expires_at - now();
    assert!((590..=600).contains(&left), "{left}");
}

#[tokio::test]
async fn a_sign_in_ends_after_its_ten_minutes() {
    let app = TestApp::new().await;
    let fixture = fixture();
    let mut tx: EarlierLoginTx =
        serde_json::from_value(fixture["sign_in"]["value"].clone()).unwrap();
    tx.expires_at = now() - 1;
    let login = tx.into_login(&app, "/auth/callback");
    mount_token(
        &app.idp,
        &id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({})),
    )
    .await;
    let log = Captured::default();
    let _guard = log.install();
    let r = callback(&app, &login, &format!("?code=c0de&state={}", login.state)).await;
    assert_eq!(
        location(&r),
        "/signin?return_to=%2Fp%2Fabc%3Fv%3D2%23x&error=expired&provider=test"
    );
    assert!(log.text().contains("the sign-in took too long"));
    assert_eq!(token_requests(&app.idp).await, 0);
}

/// The provider is asked for the same thing as before. The order of the
/// parameters may differ; the random ones do.
#[tokio::test]
async fn the_authorize_request_asks_the_same_as_before() {
    let app = TestApp::new().await;
    let login = start_login(&app, "?login_hint=ada%40example.com").await;
    let captured = fixture()["authorize"]["url"].as_str().unwrap().to_string();
    let before = url::Url::parse(&captured).unwrap();
    assert_eq!(login.authorize.path(), before.path());
    let asked = |url: &url::Url| -> Vec<(String, String)> {
        let mut pairs: Vec<_> = url.query_pairs().into_owned().collect();
        for (k, v) in &mut pairs {
            if matches!(k.as_str(), "state" | "nonce" | "code_challenge") {
                *v = format!("{} characters", v.len());
            }
        }
        pairs.sort();
        pairs
    };
    assert_eq!(asked(&login.authorize), asked(&before));
}
