//! A browser's way through a sign-in against the mock provider, and a copy of
//! the sign-in cookie as parcel sealed it before `stridelabs-login`.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use parcel_server::config::Config;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stridelabs_auth::test_support::TestKey;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

/// A sign-in started at `/auth/login`.
pub struct Login {
    /// `name=value` of the login cookie.
    pub cookie: String,
    pub state: String,
    pub nonce: String,
    pub challenge: String,
    pub authorize: url::Url,
    /// The address this provider sends people back to, without the origin.
    pub callback: String,
}

pub fn set_cookies(response: &Response) -> Vec<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect()
}

/// `name=value` of the cookie `name` this response sets (with a value).
pub fn cookie_named(response: &Response, name: &str) -> Option<String> {
    set_cookies(response)
        .into_iter()
        .filter_map(|c| c.split(';').next().map(str::to_string))
        .find(|pair| pair.starts_with(&format!("{name}=")) && pair.len() > name.len() + 1)
}

pub fn location(response: &Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .expect("a redirect")
        .to_str()
        .unwrap()
        .to_string()
}

pub async fn get_with(app: &TestApp, uri: &str, cookie: Option<&str>) -> Response {
    let mut req = Request::builder()
        .uri(uri)
        .header(header::HOST, "parcel.test");
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    app.send(req.body(Body::empty()).unwrap()).await
}

pub async fn start_login(app: &TestApp, query: &str) -> Login {
    let r = get_with(app, &format!("/auth/login{query}"), None).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let authorize = url::Url::parse(&location(&r)).unwrap();
    let q: std::collections::HashMap<String, String> =
        authorize.query_pairs().into_owned().collect();
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], CLIENT_ID);
    // The first provider's address; each further one has its own.
    let callback = match query.contains("provider=other") {
        true => "/auth/callback/other",
        false => "/auth/callback",
    };
    assert_eq!(q["redirect_uri"], format!("{APP_ORIGIN}{callback}"));
    assert_eq!(q["code_challenge_method"], "S256");
    // The API is named the RFC 8707 way only (slauth logs `audience` as a
    // shape it will retire).
    assert_eq!(
        q.get("resource").map(String::as_str),
        Some(API_RESOURCE),
        "{authorize}"
    );
    assert!(!q.contains_key("audience"), "{authorize}");
    Login {
        cookie: cookie_named(&r, "__Host-parcel_login").expect("login cookie"),
        state: q["state"].clone(),
        nonce: q["nonce"].clone(),
        challenge: q["code_challenge"].clone(),
        authorize,
        callback: callback.into(),
    }
}

pub fn id_token(issuer: &str, nonce: &str, sub: &str, extra: Value) -> String {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut claims = json!({
        "iss": issuer, "aud": CLIENT_ID, "sub": sub, "nonce": nonce,
        "iat": now, "exp": now + 300,
        "email": format!("{sub}@example.com"), "email_verified": true, "name": "Ada Lovelace",
    });
    for (k, v) in extra.as_object().unwrap() {
        if v.is_null() {
            claims.as_object_mut().unwrap().remove(k);
        } else {
            claims[k] = v.clone();
        }
    }
    TestKey::primary().mint(&claims)
}

/// Answer the next code exchange (once, so a test can sign in again).
pub async fn mount_token(idp: &MockServer, id_token: &str) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "provider-access-token", "token_type": "Bearer",
            "id_token": id_token, "expires_in": 300,
        })))
        .up_to_n_times(1)
        .mount(idp)
        .await;
}

pub async fn callback(app: &TestApp, login: &Login, query: &str) -> Response {
    let uri = format!("{}{query}", login.callback);
    get_with(app, &uri, Some(&login.cookie)).await
}

/// Sign in with these ID-token claim overrides; the callback's response.
pub async fn sign_in_with(app: &TestApp, sub: &str, extra: Value) -> Response {
    let login = start_login(app, "?provider=test&return_to=/p/abc").await;
    mount_token(
        &app.idp,
        &id_token(&app.idp.uri(), &login.nonce, sub, extra),
    )
    .await;
    callback(app, &login, &format!("?code=c0de&state={}", login.state)).await
}

/// How many code exchanges `idp` has answered.
pub async fn token_requests(idp: &MockServer) -> usize {
    idp.received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.path() == "/token")
        .count()
}

pub fn new_sub() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub async fn me(app: &TestApp, session: &str) -> Response {
    get_with(app, "/api/v1/me", Some(session)).await
}

/// The PKCE S256 challenge for `verifier` (RFC 7636 §4.2).
pub fn challenge(verifier: &str) -> String {
    B64.encode(Sha256::digest(verifier.as_bytes()))
}

/// A second configured provider, `other`, at `issuer`.
pub fn add_other_provider(config: &mut Config, issuer: String) {
    let mut second = config.providers[0].clone();
    second.id = "other".into();
    second.label = "Other IdP".into();
    second.issuer = issuer;
    config.providers.push(second);
}

/// The sign-in cookie as v2026.12.25 and earlier made and read it: a frozen
/// copy, because two builds serve side by side during a rollout and a
/// rollback goes back to that one. It names no issuer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierLoginTx {
    #[serde(rename = "p")]
    pub provider: String,
    #[serde(rename = "s")]
    pub state: String,
    #[serde(rename = "n")]
    pub nonce: String,
    #[serde(rename = "v")]
    pub verifier: String,
    #[serde(rename = "r")]
    pub return_to: String,
    #[serde(rename = "x")]
    pub expires_at: i64,
}

impl EarlierLoginTx {
    fn mac(signing_key: &[u8], payload: &[u8]) -> Hmac<Sha256> {
        let hmac = |key: &[u8]| Hmac::<Sha256>::new_from_slice(key).unwrap();
        let key = hmac(signing_key).chain_update(b"parcel-cookie-v1:login");
        hmac(&key.finalize().into_bytes()).chain_update(payload)
    }

    pub fn seal(&self, signing_key: &[u8]) -> String {
        let payload = serde_json::to_vec(self).unwrap();
        let tag = Self::mac(signing_key, &payload).finalize().into_bytes();
        format!("{}.{}", B64.encode(&payload), B64.encode(tag))
    }

    pub fn open(signing_key: &[u8], raw: &str, now: i64) -> Option<Self> {
        let (payload, tag) = raw.split_once('.')?;
        let (payload, tag) = (B64.decode(payload).ok()?, B64.decode(tag).ok()?);
        Self::mac(signing_key, &payload).verify_slice(&tag).ok()?;
        let tx: Self = serde_json::from_slice(&payload).ok()?;
        Some(tx).filter(|t| t.expires_at > now)
    }

    /// [`Login`] with this cookie, as if the earlier build had begun it.
    pub fn into_login(self, app: &TestApp, callback: &str) -> Login {
        let sealed = self.seal(&app.state.config.content_signing_key);
        Login {
            cookie: format!("__Host-parcel_login={sealed}"),
            challenge: challenge(&self.verifier),
            state: self.state,
            nonce: self.nonce,
            authorize: url::Url::parse(&app.idp.uri()).unwrap(),
            callback: callback.into(),
        }
    }
}
