//! The command line's credential: an access token a provider issued to the
//! client `AUTH_<ID>_CLI_CLIENT_ID` names, for the audience `AUTH_<ID>_CLI_AUDIENCE`.
//!
//! What it is refused for is logged and never answered: telling a caller which
//! check failed helps whoever is assembling a token. A provider that can't be
//! asked is no verdict on the token at all (`AuthRejection::unavailable`).

use std::sync::{Mutex, PoisonError};

use axum::http::Method;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use stridelabs_auth::{
    screen, Audience, AuthError, ClaimChecks, JwksCache, ScopeClaim, ScopeSource, ScreenPolicy,
    Verifier,
};
use stridelabs_login::web::WebError;
use time::OffsetDateTime;

use super::provider::Provider;
use super::{provider_user, AuthRejection, AuthUser, AuthVia, APP_NAME, SCOPE_READ, SCOPE_WRITE};
use crate::config::{CliConfig, ProviderConfig};
use crate::error::AppError;
use crate::state::AppState;

/// Checks one provider's command-line tokens. Kept with the provider, since it
/// holds the provider's keys.
pub struct CliVerifier {
    checks: ClaimChecks,
    http: reqwest::Client,
    /// The verifier for the keys' address it was made with.
    current: Mutex<Option<Verifier>>,
}

impl CliVerifier {
    pub fn new(provider: &ProviderConfig, cli: &CliConfig, http: reqwest::Client) -> Self {
        let audience = Audience::Required(cli.audience.clone());
        let checks = ClaimChecks::new(&provider.issuer, audience)
            .with_string_issuer(true)
            // An ID token is typed `JWT`, and is not a credential for the API.
            .with_access_token_type(true);
        Self {
            checks: provider.with_signature_types(checks),
            http,
            current: Mutex::new(None),
        }
    }

    /// What can be said against `raw` before anybody is asked for a key, by the
    /// rules the verifier will hold it to.
    fn screen(&self, raw: &str) -> Result<(), AuthError> {
        screen::check_with(raw, ScreenPolicy::Strict, self.checks.algorithms())
    }

    /// The verifier for keys at `keys_at`: the one there is, with the keys it
    /// has fetched, unless the provider has moved them.
    fn at(&self, keys_at: &str) -> Verifier {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        match &*current {
            Some(verifier) if verifier.config().jwks_url == keys_at => verifier.clone(),
            _ => {
                let keys = JwksCache::new(keys_at, self.http.clone())
                    .with_app_name(&APP_NAME)
                    // The provider's broken key is its fault, not the token's.
                    .report_unusable_keys(true);
                let verifier =
                    Verifier::with_cache(self.checks.clone(), keys).screen(ScreenPolicy::Strict);
                current.insert(verifier).clone()
            }
        }
    }
}

/// Which client a token was issued to. slauth says it in `client_id`, Keycloak
/// in `azp`, Okta in `cid`.
#[derive(Deserialize)]
struct Client {
    #[serde(default, deserialize_with = "present")]
    client_id: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    azp: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    cid: Option<Value>,
}

impl Client {
    fn named(&self) -> impl Iterator<Item = &Value> {
        [&self.client_id, &self.azp, &self.cid]
            .into_iter()
            .flatten()
    }

    /// Named at least once, and never as another.
    fn is(&self, client_id: &str) -> bool {
        self.named().next().is_some() && self.named().all(|name| name == client_id)
    }
}

#[derive(Deserialize)]
struct Claims {
    #[serde(flatten)]
    client: Client,
    #[serde(default)]
    sub: String,
    exp: i64,
    #[serde(default, deserialize_with = "present")]
    gty: Option<Value>,
    #[serde(default)]
    scope: Option<ScopeClaim>,
    #[serde(default)]
    scp: Option<ScopeClaim>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// Who a token says it is from.
#[derive(Deserialize)]
struct Issuer {
    iss: String,
}

/// `null` is a value too: only an absent claim is `None`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// `raw`'s claims with nothing checked: only for choosing how to check it, or
/// for refusing it.
fn unverified<T: serde::de::DeserializeOwned>(raw: &str) -> Option<T> {
    let payload = B64.decode(raw.split('.').nth(1)?).ok()?;
    serde_json::from_slice(&payload).ok()
}

/// Why `/mcp` refuses `raw` before its own checks, for the log, if it does:
/// with a command-line sign-in configured, a token that names any provider's
/// command line, or that can't be read, goes no further. By name and not by
/// audience alone, because a token may carry several audiences. The issuer
/// only tells the reasons apart: it lets nothing in.
pub fn mcp_refusal(raw: &str, providers: &[ProviderConfig]) -> Option<&'static str> {
    let clients = || {
        providers
            .iter()
            .filter_map(|p| Some((p.issuer.as_str(), p.cli.as_ref()?.client_id.as_str())))
    };
    clients().next()?;
    let Some(client) = unverified::<Client>(raw) else {
        return Some("it can't be read");
    };
    let mut issuers = clients()
        .filter(|(_, id)| client.named().any(|name| name == id))
        .map(|(issuer, _)| issuer)
        .peekable();
    issuers.peek()?;
    let from = unverified::<Issuer>(raw).map(|token| token.iss);
    Some(
        match issuers.any(|issuer| from.as_deref() == Some(issuer)) {
            true => "it is a command line's",
            false => "it names a command line that its issuer doesn't have",
        },
    )
}

/// The person `raw` was issued to, for a request with this method.
pub(super) async fn cli_user(
    state: &AppState,
    raw: &str,
    method: &Method,
) -> Result<AuthUser, AuthRejection> {
    if state.providers.iter().all(|p| p.config.cli.is_none()) {
        return Err(AppError::Unauthorized(
            "this server has no command-line sign-in, so it takes no bearer token".into(),
        )
        .into());
    }
    let refused = |reason: &str| {
        tracing::info!(reason, "access token refused");
        AppError::Unauthorized(
            "this access token is not accepted: sign in with `parcel login`".into(),
        )
    };
    let (provider, cli, verifier) =
        issuer(state, raw).ok_or_else(|| refused("no command-line client at its issuer"))?;
    // What is wrong with the token itself is said before the provider is
    // needed, so an outage can't turn it into a 503. Only now, because the
    // signature types are the provider's.
    verifier.screen(raw).map_err(|e| refused(&e.to_string()))?;
    let unavailable = |error: &dyn std::fmt::Display| {
        tracing::warn!(provider = %provider.config.id, %error, "access token could not be checked");
        AuthRejection::unavailable()
    };

    // Whatever is wrong with discovery, a mistyped issuer included, isn't the
    // token's fault: a 401 would have the command line renew a good sign-in,
    // then say it was refused and to log in again.
    let keys_at = provider
        .web
        .jwks_uri()
        .await
        .map_err(|e: WebError| unavailable(&e))?;
    let claims: Claims = match verifier.at(&keys_at).verify_bearer_claims(raw).await {
        Ok(claims) => claims,
        // Not the library's ready-made mapping, which answers 500 for these.
        // `UnseenKid` is what a good token gets for up to half a minute after
        // the provider starts signing with a new key.
        Err(e @ (AuthError::Jwks(_) | AuthError::UnseenKid | AuthError::UnusableKey(_))) => {
            return Err(unavailable(&e))
        }
        Err(e) => return Err(refused(&e.to_string()).into()),
    };
    if !claims.client.is(&cli.client_id) {
        return Err(refused("issued to another client").into());
    }
    if claims.gty.is_some() {
        return Err(refused("a machine's token, not a person's (gty)").into());
    }
    if claims.sub.trim().is_empty() {
        return Err(refused("no subject").into());
    }
    let expires_at = OffsetDateTime::from_unix_timestamp(claims.exp)
        .map_err(|_| refused("an expiry out of range"))?;

    let scopes = ScopeSource::ScopeThenScp.scopes(claims.scope, claims.scp);
    let needed = match *method {
        Method::GET | Method::HEAD => SCOPE_READ,
        _ => SCOPE_WRITE,
    };
    if !scopes.contains(needed) {
        return Err(AppError::Forbidden(format!(
            "this sign-in doesn't have the scope {needed}, which this request needs"
        ))
        .into());
    }
    let user = provider_user(
        state,
        &provider.config.id,
        &claims.sub,
        claims.email.as_deref(),
        claims.name.as_deref().unwrap_or_default(),
        AuthVia::Cli {
            write: scopes.contains(SCOPE_WRITE),
            expires_at,
        },
    )
    .await?;
    Ok(user)
}

/// The provider `raw` says it is from, if it has a command-line client. The
/// claim isn't believed: it only picks whose rules and keys to check it with,
/// among the configured ones, so no token can make parcel ask anybody else.
fn issuer<'a>(
    state: &'a AppState,
    raw: &str,
) -> Option<(&'a Provider, &'a CliConfig, &'a CliVerifier)> {
    let Issuer { iss } = unverified(raw)?;
    state.providers.iter().find_map(|p| {
        let cli = p.config.cli.as_ref().filter(|_| p.config.issuer == iss)?;
        Some((p, cli, p.cli.as_ref()?))
    })
}
