//! The signed code exchange (`AUTH_<ID>_CLIENT_KEY`, `private_key_jwt`)
//! against a fake of slauth's token endpoint, which registers the client
//! either as public (any assertion is ignored, `client_id` is required) or as
//! confidential (a valid, unused assertion is required and nothing beside
//! it). The rules are slauth's `docs/app-port-guide.md`, section 13a.
//!
//! The fake's own refusals are tested first: the other tests mean nothing
//! against a fake that accepts everything.

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use common::{change_discovery, mount_provider, test_config, CLIENT_ID};
use jsonwebtoken::jwk::Jwk;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use parcel_server::auth::cookie::LoginTx;
use parcel_server::auth::provider::Provider;
use parcel_server::config::{Secret, LOCAL_CLIENT_KEY_THUMBPRINT};
use serde_json::{json, Value};
use stridelabs_auth::test_support::TestKey;
use stridelabs_auth::AssertionSigner;
use stridelabs_login::web::WebSignedIn;
use url::form_urlencoded;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const LOCAL_KEY: &str = include_str!("../../../dev/slauth/parcel-client-key.pem");
/// Its public half as slauth's `client-key new` printed it (dev/slauth/README.md).
const LOCAL_JWK: &str = r#"{"kty":"OKP","crv":"Ed25519","x":"0K4twcyflXiqtC97dTc74LJ0vBHI6v7f7W8QFHHVY3U","kid":"6j887ls5AY8Kc2y344UQuxC7x-dJjhjxObRZIRbqNqg","alg":"EdDSA","use":"sig"}"#;
const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
const REDIRECT: &str = "https://parcel.test/auth/callback";
const NONCE: &str = "n0nce";
const SECRET: &str = "s3 cret";
/// `parcel:s3+cret`: each half is form-encoded first (RFC 6749 §2.3.1).
const SECRET_AS_BASIC: &str = "Basic cGFyY2VsOnMzK2NyZXQ=";

#[derive(Clone, Copy, PartialEq)]
enum Registration {
    Public,
    /// With a key.
    Confidential,
    /// With [`SECRET`], as Okta and Keycloak register parcel.
    Secret,
}

/// slauth's token endpoint, as far as client authentication goes.
#[derive(Clone)]
struct TokenEndpoint {
    registration: Registration,
    issuer: String,
    spent: Arc<Mutex<HashSet<String>>>,
}

impl TokenEndpoint {
    /// Why the request isn't authenticated, if it isn't.
    fn refusal(&self, request: &Request) -> Option<&'static str> {
        let pairs = form(request);
        let fields: HashMap<&str, &str> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        if fields.len() != pairs.len() {
            return Some("a repeated parameter");
        }
        if self.registration == Registration::Public {
            // Whatever else is sent is ignored.
            return (fields.get("client_id") != Some(&CLIENT_ID)).then_some("no client_id");
        }
        if self.registration == Registration::Secret {
            // In the header or in the form, never both (RFC 6749 §2.3).
            let known = match request.headers.get("authorization") {
                Some(basic) => basic == SECRET_AS_BASIC && !fields.contains_key("client_secret"),
                None => {
                    fields.get("client_id") == Some(&CLIENT_ID)
                        && fields.get("client_secret") == Some(&SECRET)
                }
            };
            return (!known).then_some("no such client and secret");
        }
        if request.headers.contains_key("authorization") {
            return Some("an Authorization header beside the assertion");
        }
        if fields.get("client_secret").is_some_and(|s| !s.is_empty()) {
            return Some("a client_secret beside the assertion");
        }
        if fields.get("client_id").is_some_and(|id| *id != CLIENT_ID) {
            return Some("another client_id");
        }
        if fields.get("client_assertion_type") != Some(&ASSERTION_TYPE) {
            return Some("no assertion type");
        }
        let Some(assertion) = fields.get("client_assertion") else {
            return Some("no assertion");
        };
        let jwk: Jwk = serde_json::from_str(LOCAL_JWK).unwrap();
        let Ok(header) = jsonwebtoken::decode_header(assertion) else {
            return Some("unreadable");
        };
        if header.kid.as_deref() != Some(LOCAL_CLIENT_KEY_THUMBPRINT) {
            return Some("an unregistered kid");
        }
        // The times are checked by hand below, to slauth's rules.
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.validate_exp = false;
        validation.validate_aud = false;
        validation.required_spec_claims.clear();
        let key = DecodingKey::from_jwk(&jwk).unwrap();
        let Ok(token) = jsonwebtoken::decode::<Value>(assertion, &key, &validation) else {
            return Some("a bad signature");
        };
        let claims = token.claims;
        if claims["iss"] != CLIENT_ID || claims["sub"] != CLIENT_ID {
            return Some("another iss or sub");
        }
        if claims["aud"] != self.issuer.as_str() {
            return Some("another aud");
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let (Some(iat), Some(exp)) = (claims["iat"].as_i64(), claims["exp"].as_i64()) else {
            return Some("no iat or exp");
        };
        if exp <= now - 30 || iat > now + 30 || exp - iat > 60 {
            return Some("outside its time");
        }
        let Some(jti) = claims["jti"].as_str().filter(|j| !j.is_empty()) else {
            return Some("no jti");
        };
        if !self.spent.lock().unwrap().insert(jti.to_string()) {
            return Some("a jti already spent");
        }
        None
    }
}

impl Respond for TokenEndpoint {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if let Some(why) = self.refusal(request) {
            return ResponseTemplate::new(400)
                .set_body_json(json!({"error": "invalid_client", "error_description": why}));
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let id_token = TestKey::primary().mint(&json!({
            "iss": self.issuer, "aud": CLIENT_ID, "sub": "ada", "nonce": NONCE,
            "iat": now, "exp": now + 300, "email": "ada@example.com",
        }));
        ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "at", "token_type": "Bearer", "id_token": id_token,
        }))
    }
}

/// A request's form, in the order it was sent.
fn form(request: &Request) -> Vec<(String, String)> {
    form_urlencoded::parse(&request.body).into_owned().collect()
}

fn field(request: &Request, name: &str) -> Option<String> {
    form(request)
        .into_iter()
        .find_map(|(k, v)| (k == name).then_some(v))
}

struct Slauth(MockServer);

impl Slauth {
    async fn start(registration: Registration) -> Self {
        Self::start_at(MockServer::start().await, registration).await
    }

    async fn start_at(server: MockServer, registration: Registration) -> Self {
        let endpoint = TokenEndpoint {
            registration,
            issuer: server.uri(),
            spent: Arc::default(),
        };
        Self::answering(server, endpoint).await
    }

    async fn answering(server: MockServer, answer: impl Respond + 'static) -> Self {
        mount_provider(&server).await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(answer)
            .mount(&server)
            .await;
        Self(server)
    }

    /// Parcel's side, with this key (or none) and secret (or none).
    fn parcel(&self, pem: Option<&str>, secret: Option<&str>) -> Provider {
        let mut config = test_config(&self.0.uri()).providers.remove(0);
        config.client_key =
            pem.map(|pem| AssertionSigner::from_pkcs8_pem(CLIENT_ID, self.0.uri(), pem).unwrap());
        config.client_secret = secret.map(|s| Secret(s.into()));
        Provider::new(config, REDIRECT.into(), reqwest::Client::new())
    }

    /// The exchanges received, oldest first.
    async fn exchanges(&self) -> Vec<Request> {
        let mut all = self.0.received_requests().await.unwrap();
        all.retain(|r| r.url.path() == "/token");
        all
    }

    /// Send a hand-made exchange; the reason it is refused, if it is.
    async fn send(&self, fields: &[(&str, &str)], authorization: Option<&str>) -> Option<String> {
        let mut request = reqwest::Client::new()
            .post(format!("{}/token", self.0.uri()))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(fields)
                    .finish(),
            );
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        let body: Value = request.send().await.unwrap().json().await.unwrap();
        body["error_description"].as_str().map(String::from)
    }
}

/// Finish a sign-in whose nonce the fake knows; the error as parcel logs it.
async fn redeem(provider: &Provider) -> Result<WebSignedIn, String> {
    let begun: LoginTx = serde_json::from_value(json!({
        "p": provider.config.id, "s": "st4te", "n": NONCE, "v": "verifier",
        "r": "/", "x": 4_102_444_800_u64,
    }))
    .unwrap();
    let finished = provider.web.finish(&begun, "code=c0de&state=st4te").await;
    finished.map_err(|e| provider.explain(&e))
}

async fn refused(provider: &Provider) -> String {
    match redeem(provider).await {
        Ok(_) => panic!("the exchange was accepted"),
        Err(e) => e,
    }
}

/// An Ed25519 key the fake doesn't know.
fn another_key() -> String {
    use base64::Engine as _;
    let der = [
        &[
            0x30, 0x2e, 2, 1, 0, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 4, 0x22, 4, 0x20,
        ][..],
        &[7; 32],
    ]
    .concat();
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n")
}

#[tokio::test]
async fn the_fake_refuses_what_slauth_refuses() {
    let slauth = Slauth::start(Registration::Confidential).await;
    let issuer = slauth.0.uri();
    let assertion = |aud: &str| {
        let signer = AssertionSigner::from_pkcs8_pem(CLIENT_ID, aud, LOCAL_KEY).unwrap();
        signer.sign().unwrap().as_str().to_string()
    };
    let signed = |assertion| {
        [
            ("client_id", CLIENT_ID),
            ("client_assertion_type", ASSERTION_TYPE),
            ("client_assertion", assertion),
        ]
    };
    let good = assertion(&issuer);
    // Refused for the header or the secret, before the assertion is spent.
    let why = slauth.send(&signed(&good), Some("Bearer x")).await;
    assert_eq!(
        why.as_deref(),
        Some("an Authorization header beside the assertion")
    );
    let mut with_secret = signed(&good).to_vec();
    with_secret.push(("client_secret", "s"));
    let why = slauth.send(&with_secret, None).await;
    assert_eq!(why.as_deref(), Some("a client_secret beside the assertion"));
    // Good once, never twice.
    assert_eq!(slauth.send(&signed(&good), None).await, None);
    let why = slauth.send(&signed(&good), None).await;
    assert_eq!(why.as_deref(), Some("a jti already spent"));

    let why = slauth.send(&[("client_id", CLIENT_ID)], None).await;
    assert_eq!(why.as_deref(), Some("no assertion type"));
    let elsewhere = assertion(&format!("{issuer}/"));
    let why = slauth.send(&signed(&elsewhere), None).await;
    assert_eq!(why.as_deref(), Some("another aud"));
    let (head, _) = good.rsplit_once('.').unwrap();
    let (_, other_signature) = elsewhere.rsplit_once('.').unwrap();
    let forged = format!("{head}.{other_signature}");
    let why = slauth.send(&signed(&forged), None).await;
    assert_eq!(why.as_deref(), Some("a bad signature"));

    let slauth = Slauth::start(Registration::Public).await;
    let without_id = &signed(&good)[1..];
    let why = slauth.send(without_id, None).await;
    assert_eq!(why.as_deref(), Some("no client_id"));
}

#[tokio::test]
async fn a_signing_parcel_signs_in_whichever_way_it_is_registered() {
    for registration in [Registration::Public, Registration::Confidential] {
        let slauth = Slauth::start(registration).await;
        let signed_in = redeem(&slauth.parcel(Some(LOCAL_KEY), None)).await;
        let signed_in = signed_in.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(signed_in.identity.email.as_deref(), Some("ada@example.com"));

        let [exchange] = &slauth.exchanges().await[..] else {
            panic!("one exchange")
        };
        assert_eq!(field(exchange, "client_id").as_deref(), Some(CLIENT_ID));
        assert_eq!(
            field(exchange, "code_verifier").as_deref(),
            Some("verifier")
        );
        assert_eq!(field(exchange, "client_secret"), None);
        assert!(!exchange.headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn every_exchange_signs_a_new_assertion() {
    let slauth = Slauth::start(Registration::Confidential).await;
    let parcel = slauth.parcel(Some(LOCAL_KEY), None);
    // The same code again, as a reloaded callback sends it.
    for _ in 0..3 {
        redeem(&parcel).await.unwrap_or_else(|e| panic!("{e}"));
    }
    let sent: HashSet<_> = slauth
        .exchanges()
        .await
        .iter()
        .map(|r| field(r, "client_assertion").expect("an assertion"))
        .collect();
    assert_eq!(sent.len(), 3);
}

/// Without a key nothing changes: this is the request parcel has always sent.
#[tokio::test]
async fn without_a_key_the_exchange_is_as_it_was() {
    let slauth = Slauth::start(Registration::Public).await;
    redeem(&slauth.parcel(None, None))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let [exchange] = &slauth.exchanges().await[..] else {
        panic!("one exchange")
    };
    assert_eq!(
        String::from_utf8_lossy(&exchange.body),
        "grant_type=authorization_code&code=c0de\
         &redirect_uri=https%3A%2F%2Fparcel.test%2Fauth%2Fcallback\
         &code_verifier=verifier&client_id=parcel"
    );
    assert!(!exchange.headers.contains_key("authorization"));

    // A client secret still means Basic, with nothing signed.
    redeem(&slauth.parcel(None, Some("s3cret")))
        .await
        .expect_err("the fake's public client needs client_id in the form");
    let exchange = slauth.exchanges().await.pop().unwrap();
    assert!(exchange.headers["authorization"]
        .to_str()
        .unwrap()
        .starts_with("Basic "));
    assert_eq!(field(&exchange, "client_assertion"), None);
}

#[tokio::test]
async fn a_refused_client_is_told_what_to_check() {
    let slauth = Slauth::start(Registration::Confidential).await;
    // The required update: a parcel that doesn't sign.
    let error = refused(&slauth.parcel(None, None)).await;
    assert!(error.contains("invalid_client"), "{error}");
    assert!(error.contains("neither AUTH_TEST_CLIENT_KEY"), "{error}");
    // The wrong key: named by its public id, never quoted.
    let wrong = another_key();
    let parcel = slauth.parcel(Some(&wrong), None);
    let kid = parcel.config.client_key.as_ref().unwrap().thumbprint();
    let error = refused(&parcel).await;
    assert!(error.contains("check AUTH_TEST_CLIENT_KEY"), "{error}");
    assert!(error.contains(kid), "{error}");
    assert!(!error.contains(wrong.lines().nth(1).unwrap()), "{error}");
    let sent = slauth.exchanges().await.pop().unwrap();
    let assertion = field(&sent, "client_assertion").unwrap();
    assert!(!error.contains(&assertion), "{error}");
}

/// A client secret, for providers that register parcel as confidential
/// without a key (Okta, Keycloak): in the header unless discovery lists the
/// form alone, and in one place only.
#[tokio::test]
async fn a_client_secret_goes_where_the_provider_says() {
    for (methods, in_the_form) in [
        (json!(null), false),
        (json!(["client_secret_basic", "client_secret_post"]), false),
        (json!(["client_secret_post"]), true),
    ] {
        let server = MockServer::start().await;
        let says = json!({ "token_endpoint_auth_methods_supported": methods });
        change_discovery(&server, says).await;
        let slauth = Slauth::start_at(server, Registration::Secret).await;
        let signed_in = redeem(&slauth.parcel(None, Some(SECRET))).await;
        let signed_in = signed_in.unwrap_or_else(|e| panic!("{methods}: {e}"));
        assert_eq!(signed_in.identity.subject, "ada");
        let sent = slauth.exchanges().await.pop().unwrap();
        let header = sent
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap());
        if in_the_form {
            assert_eq!(header, None);
            assert_eq!(field(&sent, "client_id").as_deref(), Some(CLIENT_ID));
            assert_eq!(field(&sent, "client_secret").as_deref(), Some(SECRET));
        } else {
            assert_eq!(header, Some(SECRET_AS_BASIC));
            assert_eq!(field(&sent, "client_secret"), None);
        }
    }
    // The hint names the secret's setting, and not its value.
    let slauth = Slauth::start(Registration::Confidential).await;
    let error = refused(&slauth.parcel(None, Some("s3cret"))).await;
    assert_eq!(error, "invalid_client: check AUTH_TEST_CLIENT_SECRET");
}

/// `invalid_client` is a 400 or a 401 (slauth moved it); any other error
/// with the same status is not about the key.
#[tokio::test]
async fn refusals_are_read_by_error_not_status() {
    for (status, error, says) in [
        (
            400,
            "invalid_client",
            "invalid_client: check AUTH_TEST_CLIENT_KEY",
        ),
        (
            401,
            "invalid_client",
            "invalid_client: check AUTH_TEST_CLIENT_KEY",
        ),
        (400, "invalid_grant", "invalid_grant (HTTP 400)"),
        (401, "invalid_grant", "invalid_grant (HTTP 401)"),
        (400, "invalid_request", "invalid_request (HTTP 400)"),
        (503, "temporarily_unavailable", "HTTP 503"),
    ] {
        let answer = ResponseTemplate::new(status).set_body_json(json!({"error": error}));
        let slauth = Slauth::answering(MockServer::start().await, answer).await;
        let message = refused(&slauth.parcel(Some(LOCAL_KEY), None)).await;
        assert!(message.contains(says), "{message}");
        assert_eq!(
            message.contains("AUTH_TEST_CLIENT_KEY"),
            error == "invalid_client",
            "{message}"
        );
    }
}
