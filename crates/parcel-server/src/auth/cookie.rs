//! Signed cookies: the web session, and the short-lived sign-in in progress.
//!
//! Both are `base64url(payload) "." base64url(HMAC-SHA256(key, payload))`
//! with a per-purpose key ([`Config::cookie_key`]), so the server keeps no
//! session rows: a session is valid while its signature, expiry and the
//! user's `session_epoch` say so. The sealing and the attributes are
//! `stridelabs-login`'s; the values, names and keys are parcel's, and changing
//! any of them signs everyone out (`tests/cookie_formats.rs`).

use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use stridelabs_login::web::{Cookie, CookieError, CookieKey, PendingLogin};
use uuid::Uuid;

use crate::config::Config;

const SESSION_PURPOSE: &str = "session";
const LOGIN_PURPOSE: &str = "login";

/// Browsers drop cookies over ~4 KB; an ID token hint bigger than this is
/// simply not kept (logout then goes to the provider without one).
const MAX_HINT_BYTES: usize = 3500;

/// A signed-in browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    #[serde(rename = "u")]
    pub user_id: Uuid,
    /// `users.session_epoch` when issued.
    #[serde(rename = "e")]
    pub epoch: i32,
    #[serde(rename = "i")]
    pub issued_at: i64,
    #[serde(rename = "x")]
    pub expires_at: i64,
    /// Provider id.
    #[serde(rename = "p")]
    pub provider: String,
}

/// What parcel remembers of a sign-in while the browser is at the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landing {
    /// Provider id. A callback route finishes only its own provider's.
    #[serde(rename = "p")]
    pub provider: String,
    /// Same-site path to land on afterwards.
    #[serde(rename = "r")]
    pub return_to: String,
}

/// A sign-in in progress, between `/auth/login` and its callback: [`Landing`]
/// beside the state, nonce, PKCE verifier and expiry.
pub type LoginTx = PendingLogin<Landing>;

fn key(config: &Config, purpose: &str) -> CookieKey {
    CookieKey::new(&config.cookie_key(purpose)).expect("a derived key is 32 bytes")
}

pub fn seal_session(config: &Config, session: &Session) -> String {
    key(config, SESSION_PURPOSE)
        .seal(session)
        .expect("a session serializes")
}

/// A session whose signature checks out and which hasn't expired (a seal has
/// no age of its own). Whether its user still exists and its epoch is current
/// is the caller's check.
pub fn open_session(config: &Config, raw: &str, now: i64) -> Option<Session> {
    key(config, SESSION_PURPOSE)
        .open::<Session>(raw)
        .filter(|s| s.expires_at > now)
}

/// A sign-in whose signature checks out. `WebSignIn::finish` checks its age.
pub fn open_login(config: &Config, raw: &str) -> Option<LoginTx> {
    key(config, LOGIN_PURPOSE).open(raw)
}

const APP_ORIGIN: &str = "the app origin is http(s), and the name and path are fixed";

/// The session's cookie. `Cookie::host` pins it to this exact origin
/// (`__Host-`: no `Domain`, `Path=/`, `Secure`), so a sibling subdomain can't
/// plant one. Plain-http dev origins can't use prefixes.
pub fn session(config: &Config) -> Cookie {
    Cookie::host(&config.app_origin_str(), "parcel_session").expect(APP_ORIGIN)
}

/// The sign-in's cookie. A planted one would let a sibling subdomain complete
/// its own sign-in in a victim's browser, so it is pinned like the session's.
pub fn login(config: &Config) -> Cookie {
    Cookie::host(&config.app_origin_str(), "parcel_login").expect(APP_ORIGIN)
}

/// The ID-token hint's. Only `/auth/logout` reads it (and a planted one can
/// at worst send a wrong hint to the provider), so it stays out of every
/// other request.
pub fn hint(config: &Config) -> Cookie {
    Cookie::at_path(&config.app_origin_str(), "parcel_hint", "/auth/logout").expect(APP_ORIGIN)
}

pub fn set_session(config: &Config, value: &Session) -> HeaderValue {
    session(config)
        .set(&seal_session(config, value), config.session_ttl)
        .expect("a session is a few hundred bytes")
}

/// An error when the return path is too long for a cookie.
pub fn set_login(config: &Config, tx: &LoginTx) -> Result<HeaderValue, CookieError> {
    login(config).set(&key(config, LOGIN_PURPOSE).seal(tx)?, LoginTx::LIFE)
}

/// The ID token, kept only to hand back to the provider as
/// `id_token_hint` on logout. `None` if it can't be a cookie.
pub fn set_hint(config: &Config, id_token: &str) -> Option<HeaderValue> {
    if id_token.len() > MAX_HINT_BYTES {
        return None;
    }
    hint(config).set(id_token, config.session_ttl).ok()
}

/// Append `Set-Cookie` headers.
pub fn append(headers: &mut HeaderMap, cookies: impl IntoIterator<Item = HeaderValue>) {
    for c in cookies {
        headers.append(SET_COOKIE, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_session() -> Session {
        Session {
            user_id: Uuid::nil(),
            epoch: 2,
            issued_at: 100,
            expires_at: 1_000,
            provider: "okta".into(),
        }
    }

    #[test]
    fn sessions_round_trip_and_expire() {
        let config = Config::default();
        let raw = seal_session(&config, &a_session());
        assert_eq!(open_session(&config, &raw, 999), Some(a_session()));
        assert_eq!(open_session(&config, &raw, 1_000), None);
    }

    #[test]
    fn tampering_and_cross_purpose_use_fail() {
        let config = Config::default();
        let raw = seal_session(&config, &a_session());
        let (payload, sig) = raw.split_once('.').unwrap();
        let mut forged = a_session();
        forged.user_id = Uuid::max();
        let forged = seal_session(&config, &forged);
        let (forged_payload, _) = forged.split_once('.').unwrap();
        assert_eq!(
            open_session(&config, &format!("{forged_payload}.{sig}"), 0),
            None
        );
        assert_eq!(open_session(&config, payload, 0), None);
        // A login cookie never verifies as a session, even with the same shape.
        let login = key(&config, LOGIN_PURPOSE).seal(&a_session()).unwrap();
        assert_eq!(open_session(&config, &login, 0), None);
        let other = Config {
            content_signing_key: b"another-key-another-key-another-key".to_vec(),
            ..Config::default()
        };
        assert_eq!(open_session(&other, &raw, 0), None);
    }

    #[test]
    fn cookie_attributes() {
        let config = Config::default();
        let set = set_session(&config, &a_session());
        let set = set.to_str().unwrap();
        assert!(set.starts_with("__Host-parcel_session=ey"), "{set}");
        assert!(set.contains("; Path=/; Max-Age=604800;"), "{set}");
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax") && set.contains("Secure"));
        assert_eq!(login(&config).name(), "__Host-parcel_login");
        assert!(login(&config)
            .clear()
            .to_str()
            .unwrap()
            .contains("; Path=/;"));
        let kept = set_hint(&config, "a.b.c").unwrap();
        let kept = kept.to_str().unwrap();
        assert!(
            kept.starts_with("__Secure-parcel_hint=a.b.c; Path=/auth/logout;"),
            "{kept}"
        );
        assert!(set_hint(&config, "a;b").is_none());
        assert!(set_hint(&config, &"a".repeat(MAX_HINT_BYTES)).is_some());
        assert!(set_hint(&config, &"a".repeat(MAX_HINT_BYTES + 1)).is_none());

        let plain = Config {
            app_origin: url::Url::parse("http://localhost:18110").unwrap(),
            ..Config::default()
        };
        let set = set_session(&plain, &a_session());
        assert!(!set.to_str().unwrap().contains("Secure"));
        assert!(set.to_str().unwrap().starts_with("parcel_session="));
    }
}
