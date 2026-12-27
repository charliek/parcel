//! A sign-in provider's access tokens as bearer credentials on `/api/v1`: the
//! ones it issued to the command line's client, and no others. `/mcp`'s side
//! of it is in `tests/mcp.rs`.

mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use common::sign_in::*;
use common::*;
use parcel_server::config::{CliConfig, Config, McpConfig};
use parcel_types::{
    Comment, CommentVia, CreatedToken, DataSummary, DevicePollResponse, DeviceStartResponse,
    DeviceStatus, Me, PublishResult, ServerInfo, TokenList, ViewGrant,
};
use serde_json::{json, Value};
use stridelabs_auth::test_support::{MlDsaTestKey, TestClaims, TestKey};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CLI_CLIENT: &str = "parcel-cli";
const BOTH: &str = "openid parcel:read parcel:write";

fn cli() -> CliConfig {
    CliConfig {
        client_id: CLI_CLIENT.into(),
        audience: API_RESOURCE.into(),
        scopes: "openid offline_access parcel:read parcel:write".into(),
        revokes_one: true,
    }
}

/// The mock provider as slauth is set up: trusted to vouch for an email, and
/// with command-line sign-in.
async fn cli_app(adjust: impl FnOnce(&mut Config)) -> TestApp {
    TestApp::with_config(|c| {
        cli_provider(c);
        adjust(c);
    })
    .await
}

fn cli_provider(config: &mut Config) {
    config.providers[0].trust_email = true;
    config.providers[0].cli = Some(cli());
}

/// A good token's claims.
fn claims(issuer: &str, sub: &str) -> TestClaims {
    TestClaims::new(issuer, API_RESOURCE)
        .subject(sub)
        .email(format!("{sub}@example.com"))
        .claim("client_id", json!(CLI_CLIENT))
        .claim("scope", json!(BOTH))
        .expires_in(300)
}

fn mint(claims: &TestClaims) -> String {
    TestKey::primary().mint_with_typ(Some("at+jwt"), &claims.build())
}

fn good(app: &TestApp, sub: &str) -> String {
    mint(&claims(&app.idp.uri(), sub))
}

fn scoped(app: &TestApp, sub: &str, scope: &str) -> String {
    mint(&claims(&app.idp.uri(), sub).claim("scope", json!(scope)))
}

async fn get_me(app: &TestApp, token: &str) -> Response {
    app.get("/api/v1/me", Some(token)).await
}

async fn publish(app: &TestApp, token: &str, visibility: &str) -> String {
    let form = Form::new()
        .metadata(json!({ "visibility": visibility }))
        .file("index.html", "<title>t</title>");
    let response = app
        .post_multipart("/api/v1/parcels", Some(token), &form)
        .await;
    let published: PublishResult = expect_json(response, StatusCode::CREATED).await;
    published.parcel.id
}

async fn view(app: &TestApp, token: &str, id: &str) -> ViewGrant {
    let r = app
        .get(&format!("/api/v1/parcels/{id}/view"), Some(token))
        .await;
    expect_json(r, StatusCode::OK).await
}

async fn count(app: &TestApp, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_command_lines_token_is_its_person() {
    let app = cli_app(|_| {}).await;
    let sub = new_sub();
    let me: Me = expect_json(get_me(&app, &good(&app, &sub)).await, StatusCode::OK).await;
    assert_eq!(me.email, format!("{sub}@example.com"));

    // The web finds the same person by the same identity, also once the
    // address has changed at the provider.
    let renamed = json!({"email": format!("renamed-{sub}@example.com")});
    expect_status(
        sign_in_with(&app, &sub, renamed).await,
        StatusCode::SEE_OTHER,
    )
    .await;
    let again: Me = expect_json(get_me(&app, &good(&app, &sub)).await, StatusCode::OK).await;
    assert_eq!(again.id, me.id);
    assert_eq!(count(&app, "users").await, 1);
    assert_eq!(count(&app, "user_identities").await, 1);

    // Its comments say they came from a command line.
    let token = good(&app, &sub);
    let id = publish(&app, &token, "private").await;
    let r = app
        .post_json(
            &format!("/api/v1/parcels/{id}/comments"),
            Some(&token),
            &json!({"body": "hello"}),
        )
        .await;
    let comment: Comment = expect_json(r, StatusCode::CREATED).await;
    assert_eq!(comment.via, CommentVia::Cli);
}

/// The client is named in `client_id` (slauth), `azp` (Keycloak) or `cid`
/// (Okta), and the scopes in `scope` or `scp`.
#[tokio::test]
async fn each_providers_way_of_saying_it_is_read() {
    let app = cli_app(|_| {}).await;
    let issuer = app.idp.uri();
    let base = || {
        TestClaims::new(&issuer, API_RESOURCE)
            .subject("sub-ways")
            .expires_in(300)
    };
    for claims in [
        base()
            .claim("azp", json!(CLI_CLIENT))
            .claim("scope", json!(BOTH)),
        base()
            .claim("cid", json!(CLI_CLIENT))
            .claim("scp", json!(["parcel:read", "parcel:write"])),
        base()
            .claim("client_id", json!(CLI_CLIENT))
            .claim("azp", json!(CLI_CLIENT))
            .claim("cid", json!(CLI_CLIENT))
            .claim("aud", json!(["account", API_RESOURCE]))
            .claim("scope", json!(BOTH)),
    ] {
        expect_status(get_me(&app, &mint(&claims)).await, StatusCode::OK).await;
    }
}

/// Each token here is good in every way but one. The answer never says which;
/// the log does.
#[tokio::test(flavor = "current_thread")]
async fn any_other_token_is_refused() {
    let app = cli_app(|_| {}).await;
    let issuer = app.idp.uri();
    let base = || claims(&issuer, "sub-bad");
    let without = |name: &str, claims: TestClaims| {
        let mut claims = claims.build();
        claims.as_object_mut().unwrap().remove(name);
        TestKey::primary().mint_with_typ(Some("at+jwt"), &claims)
    };
    let client = |name: &str, value: Value| mint(&base().claim(name, value));

    let another = "issued to another client";
    let machine = "a machine's token";
    let mut cases = vec![
        (
            "the web client's",
            client("client_id", json!(CLIENT_ID)),
            another,
        ),
        (
            "a connector's",
            client("client_id", json!("parcel-claude")),
            another,
        ),
        ("azp disagrees", client("azp", json!(CLIENT_ID)), another),
        ("cid disagrees", client("cid", json!(CLIENT_ID)), another),
        ("azp is null", client("azp", Value::Null), another),
        ("cid is a list", client("cid", json!([CLI_CLIENT])), another),
        (
            "client in another case",
            client("client_id", json!("Parcel-CLI")),
            another,
        ),
        ("no client", without("client_id", base()), another),
        ("blank subject", mint(&base().subject(" \t")), "no subject"),
        ("empty subject", mint(&base().subject("")), "no subject"),
        ("no subject", without("sub", base()), "no subject"),
        (
            "another audience",
            client("aud", json!("https://parcel.test/mcp")),
            "audience is not accepted",
        ),
        (
            "the client as audience",
            client("aud", json!(CLI_CLIENT)),
            "audience is not accepted",
        ),
        (
            "no audience",
            without("aud", base()),
            "a required claim is missing",
        ),
        (
            "expired",
            mint(&base().expires_in(-120)),
            "token has expired",
        ),
        ("no expiry", without("exp", base()), "claims are malformed"),
        (
            "not valid yet",
            mint(&base().not_before_in(600)),
            "token is not valid yet",
        ),
        (
            "an ID token",
            TestKey::primary().mint_with_typ(Some("JWT"), &base().build()),
            "typ",
        ),
        (
            "untyped",
            TestKey::primary().mint_with_typ(None, &base().build()),
            "typ",
        ),
        (
            "another key",
            TestKey::secondary().mint_with_kid_and_typ(
                TestKey::primary().kid(),
                Some("at+jwt"),
                &base().build(),
            ),
            "signature is invalid",
        ),
        (
            "not a token",
            "nonsense".into(),
            "no command-line client at its issuer",
        ),
        (
            "a signature that isn't base64url",
            format!("{}=", mint(&base())),
            "malformed token",
        ),
        (
            "no issuer",
            without("iss", base()),
            "no command-line client at its issuer",
        ),
        (
            "an issuer in a list",
            client("iss", json!([issuer])),
            "no command-line client at its issuer",
        ),
    ];
    for gty in [
        json!("client_credentials"),
        json!(["x"]),
        json!(""),
        Value::Null,
        json!(false),
    ] {
        cases.push(("gty", client("gty", gty), machine));
    }

    for (what, token, reason) in cases {
        let logs = Captured::default();
        let guard = logs.install();
        let r = get_me(&app, &token).await;
        drop(guard);
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{what}");
        let message = expect_error(r, StatusCode::UNAUTHORIZED).await;
        assert!(
            message.starts_with("this access token is not accepted"),
            "{what}: {message}"
        );
        let logs = logs.text();
        let line = logs.lines().find(|l| l.contains("access token refused"));
        assert!(
            line.is_some_and(|l| l.contains(reason)),
            "{what}: {line:?}\n{logs}"
        );
        assert!(
            !logs.contains(&token) || token == "nonsense",
            "{what}: the token is logged"
        );
        assert_eq!(count(&app, "users").await, 0, "{what}: nobody is created");
    }
}

/// A key the provider doesn't have, when its keys were fetched to find that
/// out: a refusal, not an outage.
#[tokio::test]
async fn a_key_the_provider_doesnt_have_is_refused() {
    let app = cli_app(|_| {}).await;
    let token = TestKey::secondary()
        .mint_with_typ(Some("at+jwt"), &claims(&app.idp.uri(), "sub-k").build());
    expect_status(get_me(&app, &token).await, StatusCode::UNAUTHORIZED).await;
    assert_eq!(jwks_user_agents(&app.idp).await.len(), 1);
}

/// Repeated claims can't show one reader one client and another reader another.
#[tokio::test]
async fn a_claim_given_twice_is_refused() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use base64::Engine as _;

    /// Serializes a claim twice, which a map can't hold.
    struct Twice(Value, &'static str, Value);
    impl serde::Serialize for Twice {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let claims = self.0.as_object().unwrap();
            let mut map = s.serialize_map(None)?;
            map.serialize_entry(self.1, &self.2)?;
            for (name, value) in claims {
                map.serialize_entry(name, value)?;
            }
            map.end()
        }
    }

    let app = cli_app(|_| {}).await;
    for (name, first) in [
        ("client_id", json!(CLIENT_ID)),
        ("client_id", json!(CLI_CLIENT)),
        ("sub", json!("somebody-else")),
        ("iss", json!("https://elsewhere.example")),
    ] {
        let twice = Twice(claims(&app.idp.uri(), "sub-twice").build(), name, first);
        let token = TestKey::primary().mint_with_typ(Some("at+jwt"), &twice);
        let payload = B64.decode(token.split('.').nth(1).unwrap()).unwrap();
        let payload = String::from_utf8(payload).unwrap();
        assert_eq!(payload.matches(&format!("\"{name}\":")).count(), 2);
        expect_status(get_me(&app, &token).await, StatusCode::UNAUTHORIZED).await;
    }
    expect_status(get_me(&app, &good(&app, "sub-twice")).await, StatusCode::OK).await;
}

/// The token's issuer picks among the configured providers and is never an
/// address to ask.
#[tokio::test]
async fn an_unknown_issuer_is_refused_without_asking_anyone() {
    let stranger = MockServer::start().await;
    mount_provider(&stranger).await;
    let quiet = MockServer::start().await;
    mount_provider(&quiet).await;
    let issuer = quiet.uri();
    // `other` is configured, but has no command-line client.
    let app = cli_app(|c| {
        add_other_provider(c, issuer);
        c.providers[1].cli = None;
    })
    .await;
    for iss in [
        stranger.uri(),
        quiet.uri(),
        format!("{}/", app.idp.uri()),
        app.idp.uri().to_uppercase(),
    ] {
        let r = get_me(&app, &mint(&claims(&iss, "sub-x"))).await;
        expect_status(r, StatusCode::UNAUTHORIZED).await;
    }
    for server in [&stranger, &quiet, &app.idp] {
        let asked = server.received_requests().await.unwrap_or_default();
        assert!(asked.is_empty(), "{asked:?}");
    }
}

/// A token whose header already rules it out is refused before the provider
/// is asked for anything, so it can't cause a fetch or be taken for an outage.
#[tokio::test]
async fn a_token_ruled_out_by_its_header_asks_nobody() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use base64::Engine as _;

    let app = cli_app(|_| {}).await;
    let token = good(&app, "sub-h");
    let (_, signed) = token.split_once('.').unwrap();
    let with_header = |header: Value| format!("{}.{signed}", B64.encode(header.to_string()));
    let kid = TestKey::primary().kid();
    for header in [
        json!({"alg": "HS256", "typ": "at+jwt", "kid": kid}),
        json!({"alg": "ES256", "typ": "at+jwt", "kid": kid}),
        json!({"alg": "none", "typ": "at+jwt", "kid": kid}),
        json!({"alg": "RS256", "typ": "at+jwt"}),
        json!({"alg": "RS256", "typ": "at+jwt", "kid": kid, "crit": ["x"]}),
    ] {
        let r = get_me(&app, &with_header(header.clone())).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{header}");
        assert!(
            app.idp.received_requests().await.unwrap().is_empty(),
            "{header}"
        );
    }
}

// --- ML-DSA-44 (from slauth alone) -----------------------------------------

fn mint_ml_dsa(claims: &TestClaims) -> String {
    MlDsaTestKey::primary().mint(&claims.build())
}

/// The mock provider under slauth's id, publishing both its keys.
async fn slauth_app(adjust: impl FnOnce(&mut Config)) -> TestApp {
    let app = cli_app(|c| {
        c.providers[0].id = "slauth".into();
        adjust(c);
    })
    .await;
    publish_both_keys(&app.idp).await;
    app
}

#[tokio::test]
async fn slauths_tokens_may_be_signed_either_way() {
    let app = slauth_app(|_| {}).await;
    let claims = claims(&app.idp.uri(), "sub-pq");
    let rs256: Me = expect_json(get_me(&app, &mint(&claims)).await, StatusCode::OK).await;
    let ml_dsa: Me = expect_json(get_me(&app, &mint_ml_dsa(&claims)).await, StatusCode::OK).await;
    assert_eq!(ml_dsa.id, rs256.id);
    assert_eq!(ml_dsa.email, "sub-pq@example.com");
    publish(&app, &mint_ml_dsa(&claims), "private").await;

    let reads = mint_ml_dsa(&claims.claim("scope", json!("parcel:read")));
    expect_status(get_me(&app, &reads).await, StatusCode::OK).await;
    let r = app
        .post_multipart("/api/v1/parcels", Some(&reads), &Form::new())
        .await;
    let message = expect_error(r, StatusCode::FORBIDDEN).await;
    assert!(message.contains("scope parcel:write,"), "{message}");
}

/// Each token here is good in every way but one.
#[tokio::test(flavor = "current_thread")]
async fn slauths_ml_dsa_tokens_are_held_to_the_same_rules() {
    let app = slauth_app(|_| {}).await;
    let issuer = app.idp.uri();
    let base = || claims(&issuer, "sub-bad");
    let (ml_dsa, rsa) = (MlDsaTestKey::primary(), TestKey::primary());
    let with = |name: &str, value: Value| mint_ml_dsa(&base().claim(name, value));
    let header = json!({"alg": "ML-DSA-44", "typ": "at+jwt", "kid": ml_dsa.kid(), "crit": ["x"]});
    let payload = base().build().to_string();
    for (what, token, reason) in [
        (
            "another key",
            MlDsaTestKey::secondary().mint_with_kid(ml_dsa.kid(), &base().build()),
            "signature is invalid",
        ),
        (
            "the RSA key named",
            ml_dsa.mint_with_kid(rsa.kid(), &base().build()),
            "algorithm is not accepted",
        ),
        (
            "RS256, the ML-DSA key named",
            rsa.mint_with_kid_and_typ(ml_dsa.kid(), Some("at+jwt"), &base().build()),
            "algorithm is not accepted",
        ),
        (
            "an ID token",
            ml_dsa.mint_with_typ(Some("JWT"), &base().build()),
            "token type is not accepted",
        ),
        (
            "a critical header",
            ml_dsa.mint_raw(&header.to_string(), payload.as_bytes()),
            "critical header parameters are not supported",
        ),
        (
            "the web client's",
            with("client_id", json!(CLIENT_ID)),
            "issued to another client",
        ),
        (
            "a machine's",
            with("gty", json!("client_credentials")),
            "a machine's token",
        ),
        (
            "another audience",
            with("aud", json!("https://parcel.test/mcp")),
            "audience is not accepted",
        ),
        (
            "expired",
            mint_ml_dsa(&base().expires_in(-120)),
            "token has expired",
        ),
    ] {
        let logs = Captured::default();
        let guard = logs.install();
        let r = get_me(&app, &token).await;
        drop(guard);
        expect_error(r, StatusCode::UNAUTHORIZED).await;
        let logs = logs.text();
        let line = logs.lines().find(|l| l.contains("access token refused"));
        assert!(
            line.is_some_and(|l| l.contains(reason)),
            "{what}: {line:?}\n{logs}"
        );
        assert!(!logs.contains(&token), "{what}: the token is logged");
    }
    assert_eq!(count(&app, "users").await, 0, "nobody is created");
}

/// The configured id decides, whatever the token and the published keys say:
/// another provider's ML-DSA-44 token is refused before anybody is asked.
#[tokio::test(flavor = "current_thread")]
async fn no_other_providers_tokens_may_be_ml_dsa() {
    let other = MockServer::start().await;
    mount_provider(&other).await;
    publish_both_keys(&other).await;
    let issuer = other.uri();
    let app = slauth_app(|c| add_other_provider(c, issuer)).await;
    let claims = |issuer: &str| claims(issuer, "sub-other");

    let logs = Captured::default();
    let guard = logs.install();
    let r = get_me(&app, &mint_ml_dsa(&claims(&other.uri()))).await;
    drop(guard);
    expect_error(r, StatusCode::UNAUTHORIZED).await;
    let logs = logs.text();
    let line = logs.lines().find(|l| l.contains("access token refused"));
    assert!(
        line.is_some_and(|l| l.contains("malformed token")),
        "{logs}"
    );
    assert!(other.received_requests().await.unwrap().is_empty());

    for good in [
        mint(&claims(&other.uri())),
        mint_ml_dsa(&claims(&app.idp.uri())),
    ] {
        expect_status(get_me(&app, &good).await, StatusCode::OK).await;
    }
}

/// While slauth is away a good token of either kind waits, and a bad one is
/// still refused.
#[tokio::test(flavor = "current_thread")]
async fn an_outage_at_slauth_excuses_no_bad_token() {
    let app = slauth_app(|_| {}).await;
    Mock::given(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(1)
        .mount(&app.idp)
        .await;
    let claims = claims(&app.idp.uri(), "sub-out");
    let ml_dsa = mint_ml_dsa(&claims);
    for token in [&mint(&claims), &ml_dsa] {
        let r = get_me(&app, token).await;
        expect_status(r, StatusCode::SERVICE_UNAVAILABLE).await;
    }
    for (token, reason) in [
        (
            MlDsaTestKey::primary().mint_with_kid("", &claims.build()),
            "token is missing a key id",
        ),
        (format!("{ml_dsa}="), "malformed token"),
    ] {
        let logs = Captured::default();
        let guard = logs.install();
        let r = get_me(&app, &token).await;
        drop(guard);
        expect_status(r, StatusCode::UNAUTHORIZED).await;
        let logs = logs.text();
        let line = logs.lines().find(|l| l.contains("access token refused"));
        assert!(line.is_some_and(|l| l.contains(reason)), "{logs}");
    }
}

/// An ML-DSA-44 token is about 4 KiB, which nothing between the socket and the
/// routes may find too long.
#[tokio::test]
async fn a_token_of_four_kilobytes_gets_through() {
    let app = slauth_app(|c| {
        let issuer = c.providers[0].issuer.clone();
        c.mcp = Some(McpConfig {
            provider: "slauth".into(),
            jwks_url: format!("{issuer}/jwks.json"),
            issuer,
        });
    })
    .await;
    let addr = app.listen().await;
    let http = reqwest::Client::new();
    // Longer than slauth's, to be on the safe side.
    let claims = claims(&app.idp.uri(), "sub-long").name("n".repeat(600));
    let api = mint_ml_dsa(&claims);
    let mcp = mint_ml_dsa(
        &claims
            .claim("aud", json!("https://parcel.test/mcp"))
            .claim("client_id", json!("parcel-claude")),
    );
    assert!(api.len() > 4096 && mcp.len() > 4096, "{}", api.len());

    let r = http
        .get(format!("http://{addr}/api/v1/me"))
        .header(header::HOST, "parcel.test")
        .bearer_auth(&api)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let me: Me = r.json().await.unwrap();
    assert_eq!(me.email, "sub-long@example.com");

    let r = http
        .post(format!("http://{addr}/mcp"))
        .header(header::HOST, "parcel.test")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .bearer_auth(&mcp)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

/// Two providers, each with its own command line: one's client is nobody at
/// the other, and neither are its keys' tokens for the other's audience.
#[tokio::test]
async fn each_providers_command_line_is_its_own() {
    let other = MockServer::start().await;
    mount_provider(&other).await;
    let issuer = other.uri();
    let app = cli_app(|c| {
        add_other_provider(c, issuer);
        c.providers[1].cli = Some(CliConfig {
            client_id: "other-cli".into(),
            audience: "other-api".into(),
            ..cli()
        });
    })
    .await;
    let token = |client: &str, audience: &str| {
        mint(
            &claims(&other.uri(), "sub-o")
                .claim("client_id", json!(client))
                .claim("aud", json!(audience)),
        )
    };
    expect_status(
        get_me(&app, &token("other-cli", "other-api")).await,
        StatusCode::OK,
    )
    .await;
    for (client, audience) in [(CLI_CLIENT, "other-api"), ("other-cli", API_RESOURCE)] {
        let r = get_me(&app, &token(client, audience)).await;
        expect_status(r, StatusCode::UNAUTHORIZED).await;
    }
}

/// Whatever keeps the provider's keys from being read, the token may be good:
/// a 401 would have the command line renew a good sign-in and then call it refused.
#[tokio::test]
async fn a_provider_that_cant_be_asked_is_a_503() {
    let unreadable = || ResponseTemplate::new(200).set_body_raw("<html>", "application/json");
    let keys: Value = serde_json::from_str(TestKey::primary().jwks_json()).unwrap();
    let mut enc = keys.clone();
    enc["keys"][0]["use"] = json!("enc");
    let discovery = "/.well-known/openid-configuration";
    let pool = migrated_pool().await;
    // A failing status comes with the document that would otherwise do, so
    // only the status is wrong with it.
    for (what, at, status, instead) in [
        ("discovery is down", discovery, 500, None),
        ("discovery is missing", discovery, 404, None),
        (
            "discovery is unreadable",
            discovery,
            200,
            Some(unreadable()),
        ),
        ("the keys are down", "/jwks.json", 500, None),
        ("the keys are missing", "/jwks.json", 404, None),
        (
            "the keys are unreadable",
            "/jwks.json",
            200,
            Some(unreadable()),
        ),
        (
            "the key is unusable",
            "/jwks.json",
            200,
            Some(ResponseTemplate::new(200).set_body_json(&enc)),
        ),
    ] {
        let app = TestApp::over(pool.clone(), cli_provider).await;
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(instead.unwrap_or_else(|| {
                let document = match at {
                    "/jwks.json" => keys.clone(),
                    _ => common::discovery(&app.idp.uri()),
                };
                ResponseTemplate::new(status).set_body_json(document)
            }))
            .with_priority(1)
            .mount(&app.idp)
            .await;
        let r = get_me(&app, &good(&app, "sub-out")).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "{what}");
        let body: Value = json(r).await;
        assert_eq!(
            body["error"]["type"], "Service Unavailable",
            "{what}: {body}"
        );
        // What is wrong with the token itself is still its own fault: this
        // provider, unlike slauth, has no ML-DSA-44 tokens.
        let foreign = mint_ml_dsa(&claims(&app.idp.uri(), "sub-out"));
        for token in ["nonsense", &foreign] {
            let r = get_me(&app, token).await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{what}");
        }
    }

    // A document that would do, but for whose it says it is.
    let app = TestApp::over(pool.clone(), cli_provider).await;
    let another = format!("{}/another", app.idp.uri());
    change_discovery(&app.idp, json!({ "issuer": another })).await;
    let r = get_me(&app, &good(&app, "sub-out")).await;
    assert_eq!(
        r.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "discovery is another issuer's"
    );

    // The provider signs with a new key, seconds after its keys were fetched.
    // The verifier won't fetch them again for 30 s of real time, so an attempt
    // that took that long shows nothing and is made again.
    for attempt in 1.. {
        let app = TestApp::over(pool.clone(), cli_provider).await;
        let started = Instant::now();
        expect_status(get_me(&app, &good(&app, "sub-new")).await, StatusCode::OK).await;
        let rotated = TestKey::secondary()
            .mint_with_typ(Some("at+jwt"), &claims(&app.idp.uri(), "sub-new").build());
        let status = get_me(&app, &rotated).await.status();
        if started.elapsed() < Duration::from_secs(30) {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            break;
        }
        assert!(attempt < 3, "no attempt finished inside the refetch floor");
    }
}

/// A route's address with something plausible in each parameter.
fn filled(path: &str) -> String {
    let mut uri = String::new();
    for part in path.split_inclusive('/') {
        let (name, slash) = part.strip_suffix('/').map_or((part, ""), |p| (p, "/"));
        uri += match name {
            "{id}" if path.contains("/tokens/") => "00000000-0000-0000-0000-000000000000",
            "{id}" => "abcdefghjkmn",
            "{version}" | "{number}" => "1",
            "{email}" => "x@example.com",
            "{path}" => "index.html",
            "{user_code}" => "BCDF-GHJK",
            "{collection}" | "{key}" => "k",
            other => {
                assert!(!other.starts_with('{'), "give {other} a value here");
                other
            }
        };
        uri += slash;
    }
    uri
}

/// Every documented route but the three anyone may call, so a new one is in
/// it. Reading takes `parcel:read` and everything else `parcel:write`, for a
/// route that also answers strangers too.
#[tokio::test]
async fn every_signed_in_route_enforces_the_scopes() {
    let public: BTreeSet<(String, String)> = [
        ("GET", "/api/v1/info"),
        ("POST", "/api/v1/cli/device"),
        ("POST", "/api/v1/cli/device/token"),
    ]
    .map(|(m, p)| (m.to_string(), p.to_string()))
    .into();
    let all = stridelabs_http::openapi::documented_pairs(&parcel_server::openapi::spec());
    assert!(public.is_subset(&all));

    let app = cli_app(|_| {}).await;
    let reads = scoped(&app, "sub-s", "openid parcel:read");
    let writes = scoped(&app, "sub-s", "openid parcel:write");
    let neither = scoped(&app, "sub-s", "openid parcel:reader xparcel:write");
    let none = mint(&claims(&app.idp.uri(), "sub-s").claim("scope", Value::Null));
    let send = |method: &str, path: &str, token: &str| {
        let request = Request::builder()
            .method(method)
            .uri(filled(path))
            .header(header::HOST, "parcel.test")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            // Not taken for the method, by anything.
            .header("x-http-method-override", "GET")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        app.send(request)
    };
    let mut routes: Vec<_> = all.difference(&public).cloned().collect();
    let heads: Vec<_> = routes
        .iter()
        .filter(|(m, _)| m == "GET")
        .map(|(_, p)| ("HEAD".to_string(), p.clone()))
        .collect();
    routes.extend(heads);
    assert!(routes.len() > 40, "{}", routes.len());
    for (method, path) in &routes {
        let reading = matches!(method.as_str(), "GET" | "HEAD");
        let (scope, enough, short) = match reading {
            true => ("parcel:read", &reads, &writes),
            false => ("parcel:write", &writes, &reads),
        };
        for token in [short, &neither, &none] {
            let r = send(method, path, token).await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{method} {path}");
            if method != "HEAD" {
                let message = expect_error(r, StatusCode::FORBIDDEN).await;
                assert!(
                    message.contains(&format!("scope {scope},")),
                    "{method} {path}: {message}"
                );
            }
        }
        let r = send(method, path, enough).await;
        assert_ne!(r.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
        let body = String::from_utf8(body_bytes(r).await).unwrap_or_default();
        assert!(!body.contains("have the scope"), "{method} {path}: {body}");
        // A refused token is never a stranger's view.
        let r = send(method, path, "nonsense").await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    assert_eq!(count(&app, "parcels").await, 0);
}

/// A token that ends in minutes can't be turned into one that doesn't.
#[tokio::test]
async fn it_makes_no_other_credential() {
    let app = cli_app(|_| {}).await;
    let token = good(&app, "sub-mint");
    let r = app
        .post_json("/api/v1/tokens", Some(&token), &json!({"name": "x"}))
        .await;
    let message = expect_error(r, StatusCode::FORBIDDEN).await;
    assert!(message.contains("can't create API tokens"), "{message}");
    assert_eq!(count(&app, "api_tokens").await, 0);

    let started: DeviceStartResponse = json(
        app.post_json("/api/v1/cli/device", None, &json!({"client_name": "t"}))
            .await,
    )
    .await;
    let login = format!("/api/v1/cli/device/{}", started.user_code);
    let r = app
        .post_json(&format!("{login}/approve"), Some(&token), &json!({}))
        .await;
    expect_error(r, StatusCode::FORBIDDEN).await;
    let poll = || async {
        let code = json!({"device_code": started.device_code});
        let r = app.post_json("/api/v1/cli/device/token", None, &code).await;
        json::<DevicePollResponse>(r).await.status
    };
    assert_eq!(poll().await, DeviceStatus::Pending);
    assert_eq!(count(&app, "api_tokens").await, 0);

    // Listing and ending them, and denying a login, make nothing.
    let web = token_for("sub-mint", "sub-mint@example.com");
    let made: CreatedToken = json(
        app.post_json("/api/v1/tokens", Some(&web), &json!({"name": "web"}))
            .await,
    )
    .await;
    let list: TokenList = expect_json(
        app.get("/api/v1/tokens", Some(&token)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(list.tokens.len(), 1);
    let r = app
        .delete(&format!("/api/v1/tokens/{}", made.token.id), Some(&token))
        .await;
    expect_status(r, StatusCode::NO_CONTENT).await;
    let r = app
        .post_json(&format!("{login}/deny"), Some(&token), &json!({}))
        .await;
    expect_status(r, StatusCode::NO_CONTENT).await;
}

/// `/v/{capability}/…` as the page-data address with the same capability.
fn data_address(grant: &ViewGrant) -> String {
    let url = url::Url::parse(&grant.content_url).unwrap();
    format!("/d/{}", url.path().split('/').nth(2).unwrap())
}

/// A page link is a credential of its own, so it does no more than the token
/// it was made with.
#[tokio::test]
async fn a_read_only_tokens_page_link_only_reads() {
    let app = cli_app(|_| {}).await;
    let id = publish(&app, &good(&app, "sub-ro"), "private").await;
    let writes = |grant: ViewGrant| {
        let app = &app;
        async move {
            let page = app.get_content(&grant.content_url, &[]).await;
            assert_eq!(page.status(), StatusCode::OK);
            let item = format!("{}/votes/a", data_address(&grant));
            app.content_request(Method::PUT, &item, Some("1"))
                .await
                .status()
        }
    };
    let both = view(&app, &good(&app, "sub-ro"), &id).await;
    assert_eq!(writes(both).await, StatusCode::OK);
    let read_only = scoped(&app, "sub-ro", "parcel:read");
    let link = view(&app, &read_only, &id).await;
    assert_eq!(writes(link).await, StatusCode::FORBIDDEN);

    let data = format!("/api/v1/parcels/{id}/data");
    for (token, writable) in [(&read_only, false), (&good(&app, "sub-ro"), true)] {
        let summary: DataSummary = json(app.get(&data, Some(token)).await).await;
        assert_eq!(summary.writable, writable);
    }
}

#[tokio::test]
async fn a_page_link_ends_with_the_token_it_was_made_with() {
    let app = cli_app(|_| {}).await;
    let owner = good(&app, "sub-end");
    let id = publish(&app, &owner, "internal").await;
    let now = time::OffsetDateTime::now_utc();
    for (sub, scope) in [
        ("sub-end", BOTH),
        ("sub-end", "parcel:read"),
        ("sub-visitor", "parcel:read"),
    ] {
        let link = view(&app, &scoped(&app, sub, scope), &id).await;
        let life = (link.expires_at - now).whole_seconds();
        assert!((290..=302).contains(&life), "{sub}, {scope}: {life}");
    }
    // One that outlives the configured life doesn't stretch it.
    let long = mint(&claims(&app.idp.uri(), "sub-end").expires_in(30 * 24 * 3600));
    let web = token_for("sub-end", "sub-end@example.com");
    for token in [&long, &web] {
        let life = (view(&app, token, &id).await.expires_at - now).whole_hours();
        assert!((11..=12).contains(&life), "{life}");
    }

    let short = mint(&claims(&app.idp.uri(), "sub-end").expires_in(2));
    let link = view(&app, &short, &id).await;
    let data = data_address(&link);
    let page = app.get_content(&link.content_url, &[]).await;
    assert_eq!(page.status(), StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    for r in [
        app.get_content(&link.content_url, &[]).await,
        app.content_request(Method::GET, &data, None).await,
        app.content_request(Method::PUT, &format!("{data}/votes/a"), Some("1"))
            .await,
    ] {
        assert!(r.status().is_client_error(), "{}", r.status());
    }
}

/// Which address a provider's allowed domains are held to: its own, never the
/// one another provider last gave the person.
#[tokio::test]
async fn a_provider_answers_for_its_own_address() {
    let office = |c: &mut Config| c.providers[0].allowed_domains = vec!["example.com".into()];
    let signed_in = |app: TestApp| async move {
        for (provider, email) in [(PROVIDER, "p@example.com"), ("other", "p@example.com")] {
            parcel_server::db::users::sign_in(&app.pool, provider, "sub-p", email, "P")
                .await
                .unwrap();
        }
        // The same person, renamed at the other provider.
        parcel_server::db::users::sign_in(&app.pool, "other", "sub-p", "p@elsewhere.org", "P")
            .await
            .unwrap();
        assert_eq!(count(&app, "users").await, 1, "one person");
        app
    };
    let with_other = |c: &mut Config| {
        office(c);
        add_other_provider(c, "https://other.example".into());
        c.providers[1].cli = None;
    };
    let app = signed_in(cli_app(with_other).await).await;
    let mailless = mint(&claims(&app.idp.uri(), "sub-p").without_email());
    let me: Me = expect_json(get_me(&app, &mailless).await, StatusCode::OK).await;
    assert_eq!(me.email, "p@elsewhere.org");
    // A trusted provider's own word is newer than what is stored.
    let moved = mint(&claims(&app.idp.uri(), "sub-p").email("p@elsewhere.org"));
    let message = expect_error(get_me(&app, &moved).await, StatusCode::FORBIDDEN).await;
    assert!(message.contains("domain"), "{message}");

    // An untrusted one's isn't taken, either way.
    let app = cli_app(|c| {
        with_other(c);
        c.providers[0].trust_email = false;
    })
    .await;
    let app = signed_in(app).await;
    let moved = mint(&claims(&app.idp.uri(), "sub-p").email("p@elsewhere.org"));
    expect_status(get_me(&app, &moved).await, StatusCode::OK).await;
    sqlx::query("UPDATE user_identities SET email = 'p@elsewhere.org' WHERE provider = $1")
        .bind(PROVIDER)
        .execute(&app.pool)
        .await
        .unwrap();
    let claimed = mint(&claims(&app.idp.uri(), "sub-p").email("p@example.com"));
    let message = expect_error(get_me(&app, &claimed).await, StatusCode::FORBIDDEN).await;
    assert!(message.contains("domain"), "{message}");
}

#[tokio::test]
async fn a_first_use_needs_an_email_the_provider_vouches_for() {
    let app = cli_app(|c| c.providers[0].allowed_domains = vec!["example.com".into()]).await;
    let mailless = mint(&claims(&app.idp.uri(), "sub-1").without_email());
    let message = expect_error(get_me(&app, &mailless).await, StatusCode::UNAUTHORIZED).await;
    assert!(
        message.contains("sign in to Parcel on the web"),
        "{message}"
    );
    let outside = mint(&claims(&app.idp.uri(), "sub-1").email("x@elsewhere.org"));
    expect_error(get_me(&app, &outside).await, StatusCode::FORBIDDEN).await;

    let untrusted = cli_app(|c| c.providers[0].trust_email = false).await;
    let token = good(&untrusted, "sub-1");
    let message = expect_error(get_me(&untrusted, &token).await, StatusCode::UNAUTHORIZED).await;
    assert!(
        message.contains("once before using the command line"),
        "{message}"
    );
    for app in [&app, &untrusted] {
        assert_eq!(count(app, "users").await, 0);
    }
    // One web sign-in later the same token works.
    expect_status(
        sign_in_with(&untrusted, "sub-1", json!({})).await,
        StatusCode::SEE_OTHER,
    )
    .await;
    expect_status(get_me(&untrusted, &token).await, StatusCode::OK).await;
}

#[tokio::test]
async fn a_disabled_account_is_refused() {
    let app = cli_app(|_| {}).await;
    let token = good(&app, "sub-d");
    expect_status(get_me(&app, &token).await, StatusCode::OK).await;
    sqlx::query("UPDATE users SET disabled_at = now()")
        .execute(&app.pool)
        .await
        .unwrap();
    let message = expect_error(get_me(&app, &token).await, StatusCode::FORBIDDEN).await;
    assert!(message.contains("disabled"), "{message}");
}

/// Beside a cookie the token is still the credential: a bad one isn't rescued.
#[tokio::test]
async fn a_bearer_token_goes_before_the_cookie() {
    let app = cli_app(|_| {}).await;
    let cookie = app.session_cookie("sub-web", "web@example.com").await;
    let send = |token: String| {
        let request = Request::builder()
            .uri("/api/v1/me")
            .header(header::HOST, "parcel.test")
            .header(header::COOKIE, &cookie)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        app.send(request)
    };
    let me: Me = expect_json(send(good(&app, "sub-cli")).await, StatusCode::OK).await;
    assert_eq!(me.email, "sub-cli@example.com");
    expect_status(send("nonsense".into()).await, StatusCode::UNAUTHORIZED).await;
}

/// Without the settings the build before this one's answer stands, and nobody
/// is asked about a token.
#[tokio::test]
async fn off_unless_configured() {
    let app = TestApp::new().await;
    let r = get_me(&app, &good(&app, "sub-off")).await;
    let message = expect_error(r, StatusCode::UNAUTHORIZED).await;
    assert_eq!(
        message,
        "unsupported bearer token: pass a parcel API token (pcl_…)"
    );
    assert!(app.idp.received_requests().await.unwrap().is_empty());
    let info: Value = json(app.get("/api/v1/info", None).await).await;
    assert_eq!(info["auth"]["providers"][0].get("cli"), None, "{info}");
}

#[tokio::test]
async fn info_says_how_a_command_line_signs_in() {
    let app = cli_app(|c| c.providers[0].resource = None).await;
    let info: Value = json(app.get("/api/v1/info", None).await).await;
    let mut cli = json!({
        "issuer": app.idp.uri(),
        "client_id": CLI_CLIENT,
        "scopes": "openid offline_access parcel:read parcel:write",
        "revokes_one": true,
    });
    assert_eq!(info["auth"]["providers"][0]["cli"], cli);
    let app = cli_app(|_| {}).await;
    let info: Value = json(app.get("/api/v1/info", None).await).await;
    cli["issuer"] = json!(app.idp.uri());
    cli["resource"] = json!(API_RESOURCE);
    assert_eq!(info["auth"]["providers"][0]["cli"], cli);
    let info: ServerInfo = serde_json::from_value(info).unwrap();
    assert!(info.features.iter().any(|f| f == "cli-sign-in"));
}

/// Who still uses a `pcl_` token, and with what, is in the log; the token and
/// what a client may slip into its name are not.
#[tokio::test(flavor = "current_thread")]
async fn an_old_tokens_use_is_logged() {
    let app = cli_app(|_| {}).await;
    let made: CreatedToken = json(
        app.post_json("/api/v1/tokens", Some(&user_token()), &json!({"name": "t"}))
            .await,
    )
    .await;
    let send = |token: &str, agent: Vec<u8>| {
        let request = Request::builder()
            .uri("/api/v1/me")
            .header(header::HOST, "parcel.test")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::USER_AGENT, agent)
            .body(Body::empty())
            .unwrap();
        app.send(request)
    };
    let logs = Captured::default();
    let guard = logs.install();
    let mut agent = b"parcel/0.1.2 \xff\t".to_vec();
    agent.extend(std::iter::repeat_n(b'a', 1000));
    expect_status(send(&made.secret, agent).await, StatusCode::OK).await;
    let old = logs.text();
    let cli = good(&app, "sub-log");
    expect_status(send(&cli, b"parcel/9".to_vec()).await, StatusCode::OK).await;
    expect_status(
        send("pcl_unknown", b"x".to_vec()).await,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    drop(guard);
    let lines: Vec<_> = old
        .lines()
        .filter(|l| l.contains("old token used"))
        .collect();
    let [line] = lines[..] else {
        panic!("one line: {old}")
    };
    assert!(line.contains(&made.token.id.to_string()), "{line}");
    let agent = format!("parcel/0.1.2 ??{}", "a".repeat(185));
    assert!(line.contains(&format!("user_agent=\"{agent}\"")), "{line}");
    let logs = logs.text();
    assert_eq!(logs.matches("old token used").count(), 1, "{logs}");
    assert!(!logs.contains(&made.secret) && !logs.contains(&cli));
}

/// Dev mode has one fixed person, whatever a request carries.
#[tokio::test]
async fn dev_mode_is_unchanged() {
    let app = cli_app(|c| c.auth_mode = parcel_server::config::AuthMode::Dev).await;
    let me: Me = expect_json(get_me(&app, &good(&app, "sub-dev")).await, StatusCode::OK).await;
    assert_eq!(me.email, app.state.config.dev_auth_email);
}
