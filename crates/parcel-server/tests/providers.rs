//! What parcel relies on `stridelabs-login` for at each provider, seen from
//! parcel's own routes: that a sign-in finishes only where it was begun, that
//! codes and tokens go nowhere else, which ID tokens and answers count, and
//! what a person is told when it fails.
//!
//! Each bad answer is right in every way but one, and the log says which.

mod common;

use std::sync::Arc;

use axum::http::{header, Request};
use common::sign_in::*;
use common::*;
use parcel_server::auth::provider::Provider;
use serde_json::{json, Value};
use stridelabs_auth::test_support::{MlDsaTestKey, TestKey};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{crypto::aws_lc_rs, ServerConfig};
use tokio_rustls::TlsAcceptor;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn signin_error(code: &str) -> String {
    format!("/signin?return_to=%2Fp%2Fabc&error={code}&provider=test")
}

/// Sign in at `test` with these ID-token claim overrides and callback query
/// additions: where it lands, and the log.
async fn attempt(app: &TestApp, claims: Value, more_query: &str) -> (String, String) {
    let log = Captured::default();
    let _guard = log.install();
    let login = start_login(app, "?provider=test&return_to=/p/abc").await;
    let issuer = &app.state.providers[0].config.issuer;
    let token = id_token(issuer, &login.nonce, &new_sub(), claims);
    mount_token(&app.idp, &token).await;
    let query = format!("?code=c0de&state={}{more_query}", login.state);
    let r = callback(app, &login, &query).await;
    (location(&r), log.text())
}

/// Mount `answer` in place of what the provider has at `at`.
async fn answer_with(idp: &MockServer, at: &str, answer: ResponseTemplate) {
    Mock::given(path(at))
        .respond_with(answer)
        .with_priority(1)
        .mount(idp)
        .await;
}

async fn requests_at(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

// --- Several providers -----------------------------------------------------

/// Two providers, each ready to answer any exchange with a token for
/// `nonce`, so that only a refusal keeps somebody out.
async fn two_providers() -> (TestApp, MockServer) {
    let other = MockServer::start().await;
    mount_provider(&other).await;
    let issuer = other.uri();
    (
        TestApp::with_config(|c| add_other_provider(c, issuer)).await,
        other,
    )
}

/// One address for both would let one provider have the other's code sent to
/// itself (RFC 9700 §4.4). Neither address finishes the other's sign-in, and
/// not one begun by the build before, whose cookie names no issuer.
#[tokio::test]
async fn a_sign_in_finishes_only_at_its_own_providers_address() {
    let (app, other) = two_providers().await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    for (id, elsewhere) in [
        ("test", "/auth/callback/other"),
        ("other", "/auth/callback"),
    ] {
        let from_here = start_login(&app, &format!("?provider={id}&return_to=/p/abc")).await;
        let from_before = EarlierLoginTx {
            provider: id.into(),
            state: "s".repeat(43),
            nonce: "n".repeat(43),
            verifier: "v".repeat(43),
            return_to: "/p/abc".into(),
            expires_at: now + 600,
        };
        for mut login in [from_here, from_before.into_login(&app, "")] {
            let asked = (token_requests(&app.idp).await, token_requests(&other).await);
            // Whichever provider the code is sent to would sign them in.
            for idp in [&app.idp, &other] {
                let token = id_token(&idp.uri(), &login.nonce, &new_sub(), json!({}));
                mount_token(idp, &token).await;
            }
            let own = std::mem::replace(&mut login.callback, elsewhere.into());
            let query = format!("?code=c0de&state={}", login.state);
            let log = Captured::default();
            let guard = log.install();
            let r = callback(&app, &login, &query).await;
            drop(guard);
            assert_eq!(
                location(&r),
                format!("/signin?return_to=%2Fp%2Fabc&error=expired&provider={id}")
            );
            assert!(cookie_named(&r, "__Host-parcel_session").is_none());
            assert!(log
                .text()
                .contains("it came back to another provider's address"));
            assert_eq!(
                (token_requests(&app.idp).await, token_requests(&other).await),
                asked,
                "no code went anywhere"
            );
            // At its own address the same cookie and answer are good.
            login.callback = match own.as_str() {
                "" if id == "test" => "/auth/callback".into(),
                "" => "/auth/callback/other".into(),
                _ => own,
            };
            let r = callback(&app, &login, &query).await;
            assert_eq!(location(&r), "/p/abc", "{id} at {}", login.callback);
            app.idp.reset().await;
            other.reset().await;
            mount_provider(&app.idp).await;
            mount_provider(&other).await;
        }
    }
}

/// The first provider's is `/auth/callback` and nothing else.
#[tokio::test]
async fn a_provider_has_one_address() {
    let (app, other) = two_providers().await;
    let mut login = start_login(&app, "?provider=test&return_to=/p/abc").await;
    let token = id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({}));
    mount_token(&app.idp, &token).await;
    let query = format!("?code=c0de&state={}", login.state);
    for nowhere in ["/auth/callback/test", "/auth/callback/nobody"] {
        login.callback = nowhere.into();
        let r = callback(&app, &login, &query).await;
        assert_eq!(location(&r), signin_error("expired"), "{nowhere}");
        assert!(cookie_named(&r, "__Host-parcel_session").is_none());
    }
    assert_eq!(token_requests(&app.idp).await, 0);
    assert_eq!(token_requests(&other).await, 0);
    login.callback = "/auth/callback".into();
    let r = callback(&app, &login, &query).await;
    assert_eq!(location(&r), "/p/abc");
}

// --- Where codes and tokens go ---------------------------------------------

/// A provider endpoint can't bounce the code to somewhere else.
#[tokio::test]
async fn a_redirected_code_exchange_makes_no_second_request() {
    for status in [302, 303, 307, 308] {
        let app = TestApp::new().await;
        // It would answer for the provider, whatever the method.
        let elsewhere = MockServer::start().await;
        Mock::given(path("/token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&elsewhere)
            .await;
        let target = format!("{}/token", elsewhere.uri());
        let answer = ResponseTemplate::new(status).insert_header("location", target.as_str());
        answer_with(&app.idp, "/token", answer).await;
        let (landed, log) = attempt(&app, json!({}), "").await;
        assert_eq!(requests_at(&elsewhere).await, 0, "{status}");
        assert_eq!(landed, signin_error("failed"), "{status}");
        let provider = app.idp.address();
        let why = format!("{provider} sent the request on to another address");
        assert!(log.contains(&why), "{status}: {log}");
        assert_eq!(token_requests(&app.idp).await, 1);
    }
}

/// OpenID Connect Discovery §4.3: byte for byte.
#[tokio::test]
async fn discovery_must_name_exactly_the_configured_issuer() {
    let app = TestApp::new().await;
    let near_miss = format!("{}/", app.idp.uri());
    change_discovery(&app.idp, json!({ "issuer": near_miss })).await;
    let log = Captured::default();
    let _guard = log.install();
    let r = get_with(&app, "/auth/login?return_to=/p/abc", None).await;
    assert_eq!(location(&r), signin_error("unavailable"));
    assert!(cookie_named(&r, "__Host-parcel_login").is_none());
    assert!(log.text().contains("discovery names issuer"));
}

/// `idp` over https: a TLS port in front of it. The certificate is for the
/// test key that stridelabs-auth publishes.
async fn over_https(idp: &MockServer) -> String {
    let cert = include_bytes!("fixtures/provider-cert.pem");
    let cert = CertificateDer::from_pem_slice(cert).unwrap();
    let key = PrivateKeyDer::from_pem_slice(TestKey::primary().pem().as_bytes()).unwrap();
    let provider = Arc::new(aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let behind = *idp.address();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut plain = TcpStream::connect(behind).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut tls, &mut plain).await;
            });
        }
    });
    format!("https://{address}")
}

/// An app whose provider is `idp` over https, naming `changes` in discovery.
async fn app_with_https_provider(changes: impl FnOnce(&str) -> Value) -> (TestApp, MockServer) {
    let plain = MockServer::start().await;
    mount_provider(&plain).await;
    let mut app = TestApp::with_config(|c| c.providers[0].provider_logout = true).await;
    let issuer = over_https(&app.idp).await;
    let mut document = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks.json"),
        "userinfo_endpoint": format!("{issuer}/userinfo"),
        "end_session_endpoint": format!("{issuer}/logout"),
    });
    for (k, v) in changes(&plain.uri()).as_object().unwrap() {
        document[k] = v.clone();
    }
    change_discovery(&app.idp, document).await;
    let mut config = app.state.config.providers[0].clone();
    config.issuer = issuer;
    // The state's own client, but for trusting the test certificate.
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tls_danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let callback = app.state.config.auth_callback_url(PROVIDER);
    app.state.providers = Arc::new(vec![Provider::new(config, callback, http)]);
    app.router = parcel_server::http::server::build_app(app.state.clone());
    (app, plain)
}

/// A provider reached over https can't send parcel, or the person, on to
/// plain http, where a code or a token could be read on the way.
#[tokio::test]
async fn an_https_provider_never_steps_down_to_http() {
    let no_email = || json!({ "email": null, "email_verified": null });
    // All https: signed in, also by way of userinfo.
    let (app, _) = app_with_https_provider(|_| json!({})).await;
    let userinfo = ResponseTemplate::new(200).set_body_json(json!({ "sub": "x" }));
    assert_eq!(attempt(&app, json!({}), "").await.0, "/p/abc");
    answer_with(&app.idp, "/userinfo", userinfo).await;
    let (_, log) = attempt(&app, no_email(), "").await;
    assert!(log.contains("it is about somebody else"), "asked: {log}");

    for (field, at, claims, code) in [
        ("authorization_endpoint", "authorize", json!({}), None),
        ("jwks_uri", "jwks.json", json!({}), None),
        ("token_endpoint", "token", json!({}), Some("failed")),
        ("userinfo_endpoint", "userinfo", no_email(), Some("failed")),
    ] {
        let (app, plain) =
            app_with_https_provider(|plain| json!({ field: format!("{plain}/{at}") })).await;
        let why = format!("discovery's {field} is not one a code or a token may be sent to");
        let (landed, log) = match code {
            Some(_) => attempt(&app, claims, "").await,
            // It stops before the browser leaves.
            None => {
                let log = Captured::default();
                let _guard = log.install();
                let r = get_with(&app, "/auth/login?return_to=/p/abc", None).await;
                (location(&r), log.text())
            }
        };
        assert_eq!(landed, signin_error(code.unwrap_or("unavailable")));
        assert!(log.contains(&why), "{field}: {log}");
        assert_eq!(requests_at(&plain).await, 0, "{field}");
    }

    // Signing out: the browser isn't sent there either.
    for (steps_down, goes_home) in [(false, false), (true, true)] {
        let (app, _) = app_with_https_provider(|plain| match steps_down {
            true => json!({ "end_session_endpoint": format!("{plain}/logout") }),
            false => json!({}),
        })
        .await;
        let session = app.session_cookie(&new_sub(), "ada@example.com").await;
        let request = Request::post("/auth/logout")
            .header(header::HOST, "parcel.test")
            .header(header::ORIGIN, APP_ORIGIN)
            .header(header::COOKIE, session)
            .body(axum::body::Body::empty())
            .unwrap();
        let body: Value = json(app.send(request).await).await;
        assert_eq!(body["redirect"] == "/", goes_home, "{body}");
    }
}

// --- Which answers count ---------------------------------------------------

/// Rules parcel didn't have before `stridelabs-login`.
#[tokio::test]
async fn an_id_token_must_be_whole() {
    let app = TestApp::new().await;
    // The control: nothing wrong.
    assert_eq!(attempt(&app, json!({}), "").await.0, "/p/abc");
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    // A clock up to a minute ahead of parcel's is let pass.
    for good in [json!({ "azp": CLIENT_ID }), json!({ "nbf": now + 30 })] {
        let (landed, log) = attempt(&app, good.clone(), "").await;
        assert_eq!(landed, "/p/abc", "{good}: {log}");
    }
    for (claims, why) in [
        (
            json!({ "iat": null }),
            "the ID token was refused: token rejected: claims are malformed",
        ),
        (
            json!({ "azp": "another-client" }),
            "the ID token was refused: it is for another client",
        ),
        (
            json!({ "nbf": now + 3600, "exp": now + 7200 }),
            "the ID token was refused: token rejected: token is not valid yet",
        ),
    ] {
        let (landed, log) = attempt(&app, claims.clone(), "").await;
        assert_eq!(landed, signin_error("failed"), "{claims}");
        assert!(log.contains(why), "{claims}: {log}");
    }
}

/// RS256 alone, which every provider must offer (OpenID Connect Core §15.1).
#[tokio::test]
async fn an_id_token_is_signed_with_rs256() {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    let app = TestApp::new().await;
    let key = TestKey::primary();
    for (alg, signs_in) in [(Algorithm::RS256, true), (Algorithm::RS384, false)] {
        let login = start_login(&app, "?return_to=/p/abc").await;
        let good = id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({}));
        let claims = jsonwebtoken::dangerous::insecure_decode::<Value>(&good).unwrap();
        let mut header = Header::new(alg);
        header.kid = Some(key.kid().into());
        let signer = EncodingKey::from_rsa_pem(key.pem().as_bytes()).unwrap();
        let token = encode(&header, &claims.claims, &signer).unwrap();
        mount_token(&app.idp, &token).await;
        let log = Captured::default();
        let _guard = log.install();
        let r = callback(&app, &login, &format!("?code=c0de&state={}", login.state)).await;
        if signs_in {
            assert_eq!(location(&r), "/p/abc");
        } else {
            assert_eq!(location(&r), signin_error("failed"));
            let log = log.text();
            assert!(log.contains("algorithm is not accepted"), "{log}");
        }
    }
}

/// slauth's too: only its access tokens may be ML-DSA-44.
#[tokio::test]
async fn slauths_id_tokens_are_signed_with_rs256_too() {
    let app = TestApp::with_config(|c| c.providers[0].id = "slauth".into()).await;
    publish_both_keys(&app.idp).await;
    for signs_in in [true, false] {
        let login = start_login(&app, "?return_to=/p/abc").await;
        let good = id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({}));
        let claims = jsonwebtoken::dangerous::insecure_decode::<Value>(&good).unwrap();
        let token = match signs_in {
            true => good,
            false => MlDsaTestKey::primary().mint_with_typ(Some("JWT"), &claims.claims),
        };
        mount_token(&app.idp, &token).await;
        let log = Captured::default();
        let _guard = log.install();
        let r = callback(&app, &login, &format!("?code=c0de&state={}", login.state)).await;
        if signs_in {
            assert_eq!(location(&r), "/p/abc");
        } else {
            let refused = "/signin?return_to=%2Fp%2Fabc&error=failed&provider=slauth";
            assert_eq!(location(&r), refused);
            let log = log.text();
            assert!(log.contains("the ID token was refused"), "{log}");
            assert!(log.contains("malformed token"), "{log}");
        }
    }
}

/// RFC 9207: a provider that says it names itself in its answers has to.
#[tokio::test]
async fn a_provider_that_announces_iss_must_send_it() {
    let app = TestApp::new().await;
    let says = json!({ "authorization_response_iss_parameter_supported": true });
    change_discovery(&app.idp, says).await;
    let encode = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let iss = format!("&iss={}", encode(&app.idp.uri()));
    assert_eq!(attempt(&app, json!({}), &iss).await.0, "/p/abc");
    let exchanges = token_requests(&app.idp).await;
    let (landed, log) = attempt(&app, json!({}), "").await;
    assert_eq!(landed, signin_error("issuer"));
    assert!(log.contains("the callback came from another issuer"));
    // Its refusals too.
    let (landed, _) = attempt(&app, json!({}), "&error=access_denied").await;
    assert_eq!(landed, signin_error("issuer"));
    assert_eq!(token_requests(&app.idp).await, exchanges);
}

/// One that lists its PKCE methods must have S256 among them; one that lists
/// none is asked anyway.
#[tokio::test]
async fn a_provider_must_take_s256() {
    for (methods, begins) in [
        (json!(["plain", "S256"]), true),
        (json!(null), true),
        (json!(["plain"]), false),
    ] {
        let app = TestApp::new().await;
        let says = json!({ "code_challenge_methods_supported": methods });
        change_discovery(&app.idp, says).await;
        let log = Captured::default();
        let _guard = log.install();
        let r = get_with(&app, "/auth/login?return_to=/p/abc", None).await;
        if begins {
            assert!(location(&r).starts_with(&app.idp.uri()), "{methods}");
        } else {
            assert_eq!(location(&r), signin_error("unavailable"));
            assert!(log.text().contains("does not support the S256 PKCE method"));
        }
    }
}

// --- What the person is told -----------------------------------------------

/// `unavailable` asks the person to try again in a moment, so it is for a
/// provider that is away, or something answering in its place; whatever would
/// fail again is `failed`. Nobody is signed in either way.
#[tokio::test]
async fn an_outage_is_told_from_a_refusal() {
    let json_answer = |status: u16, body: Value| ResponseTemplate::new(status).set_body_json(body);
    let page = |status: u16| ResponseTemplate::new(status).set_body_string("<h1>Not here</h1>");
    let nobody = json!({ "email": null, "email_verified": null });
    type Case = (
        &'static str,
        Option<(&'static str, ResponseTemplate)>,
        Value,
        &'static str,
        &'static str,
        &'static str,
    );
    let cases: Vec<Case> = vec![
        // The provider is away…
        (
            "the token endpoint is down",
            Some(("/token", page(503))),
            json!({}),
            "",
            "unavailable",
            "the provider answered HTTP 503",
        ),
        // …or a proxy answers while it restarts…
        (
            "a proxy has no token endpoint",
            Some(("/token", page(404))),
            json!({}),
            "",
            "unavailable",
            "the provider answered HTTP 404",
        ),
        (
            "the keys can't be had",
            Some(("/jwks.json", page(503))),
            json!({}),
            "",
            "unavailable",
            "the ID token could not be checked",
        ),
        // …or it says so itself.
        (
            "it sends the browser back at once",
            None,
            json!({}),
            "&error=temporarily_unavailable",
            "unavailable",
            "the provider refused the sign-in: temporarily_unavailable",
        ),
        // Trying again wouldn't help.
        (
            "it doesn't know the scope",
            None,
            json!({}),
            "&error=invalid_scope",
            "failed",
            "the provider refused the sign-in: invalid_scope",
        ),
        (
            "it refuses parcel",
            Some((
                "/token",
                json_answer(401, json!({ "error": "invalid_client" })),
            )),
            json!({}),
            "",
            "failed",
            "invalid_client: client \"parcel\" is unknown there",
        ),
        (
            "it refuses the code",
            Some((
                "/token",
                json_answer(400, json!({ "error": "invalid_grant" })),
            )),
            json!({}),
            "",
            "failed",
            "the provider refused: invalid_grant",
        ),
        (
            "userinfo is about somebody else",
            Some((
                "/userinfo",
                json_answer(200, json!({ "sub": "somebody-else" })),
            )),
            nobody,
            "",
            "failed",
            "it is about somebody else",
        ),
    ];
    for (what, answer, claims, query, code, why) in cases {
        let app = TestApp::new().await;
        if let Some((at, answer)) = answer {
            answer_with(&app.idp, at, answer).await;
        }
        let (landed, log) = attempt(&app, claims, query).await;
        assert_eq!(landed, signin_error(code), "{what}");
        assert!(log.contains(why), "{what}: {log}");
        assert!(log.contains("provider=test"), "{what}: {log}");
    }

    // A forged ID token, under a key id the provider does publish.
    let app = TestApp::new().await;
    let login = start_login(&app, "?return_to=/p/abc").await;
    let good = id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({}));
    let claims = jsonwebtoken::dangerous::insecure_decode::<Value>(&good).unwrap();
    let kid = TestKey::primary().kid();
    let forged = TestKey::secondary().mint_with_kid(kid, &claims.claims);
    mount_token(&app.idp, &forged).await;
    let r = callback(&app, &login, &format!("?code=c0de&state={}", login.state)).await;
    assert_eq!(location(&r), signin_error("failed"));
}

/// The log is enough to act on and holds nothing to steal, whatever the
/// token endpoint answers: a JSON error can quote the text it stopped at.
#[tokio::test]
async fn a_failed_sign_in_logs_no_code_or_token() {
    let answer = |body: String| ResponseTemplate::new(200).set_body_raw(body, "application/json");
    const ACCESS: &str = r#""access_token":"provider-access-token","token_type":"Bearer""#;
    type Answer = fn(&str) -> String;
    let cases: [(&str, Answer); 4] = [
        ("it belongs to another sign-in", |token| {
            format!(r#"{{{ACCESS},"id_token":"{token}"}}"#)
        }),
        // Cut short, a bare string, and a token where an object should be.
        ("not a token response: truncated", |token| {
            format!(r#"{{{ACCESS},"id_token":"{token}"#)
        }),
        ("not a token response: unexpected shape", |token| {
            format!(r#""provider-access-token {token}""#)
        }),
        ("not a token response: unexpected shape", |token| {
            format!(r#"{{{ACCESS},"id_token":["{token}"]}}"#)
        }),
    ];
    for (why, body) in cases {
        let app = TestApp::new().await;
        let log = Captured::default();
        let guard = log.install();
        let login = start_login(&app, "?return_to=/p/abc").await;
        let token = id_token(&app.idp.uri(), "another-nonce", &new_sub(), json!({}));
        answer_with(&app.idp, "/token", answer(body(&token))).await;
        let query = format!("?code=c0de-canary&state={}", login.state);
        let r = callback(&app, &login, &query).await;
        drop(guard);
        assert!(location(&r).starts_with("/signin?"), "{}", location(&r));
        let log = log.text();
        let line = log.lines().find(|l| l.contains("sign-in failed")).unwrap();
        assert!(line.contains("provider=test"), "{line}");
        assert!(line.contains(why), "{line}");
        // All of it, at every level.
        let (_, sealed) = login.cookie.split_once('=').unwrap();
        for secret in [
            "c0de-canary",
            &login.state,
            &login.nonce,
            sealed,
            &token,
            "provider-access-token",
        ] {
            let found = log.lines().find(|l| l.contains(secret));
            assert_eq!(found, None, "{why}: logged {secret}");
        }
    }
}

// --- The cookies on the way ------------------------------------------------

/// Browsers drop a cookie over 4,096 bytes without a word. A return path that
/// would make the sign-in's one so long is given up rather than the sign-in.
#[tokio::test]
async fn a_return_path_too_long_for_a_cookie_lands_at_home() {
    let app = TestApp::new().await;
    // Each quote is two bytes of JSON.
    for (path, lands_on) in [("a".repeat(2047), None), ("%22".repeat(2047), Some("/"))] {
        let asked = format!("/{path}");
        let login = start_login(&app, &format!("?return_to={asked}")).await;
        let r = get_with(&app, &format!("/auth/login?return_to={asked}"), None).await;
        let set = set_cookies(&r);
        assert!(set[0].starts_with("__Host-parcel_login=ey"));
        assert!(set[0].len() <= 4096, "{} bytes", set[0].len());
        let token = id_token(&app.idp.uri(), &login.nonce, &new_sub(), json!({}));
        mount_token(&app.idp, &token).await;
        let r = callback(&app, &login, &format!("?code=c0de&state={}", login.state)).await;
        assert_eq!(location(&r), lands_on.unwrap_or(&asked));
        assert!(cookie_named(&r, "__Host-parcel_session").is_some());
    }
}
