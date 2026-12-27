//! Access tokens as the mock provider issues them: to its command line, for
//! the API, and to a connector, for `/mcp`.

use parcel_server::config::{CliConfig, Config};
use serde_json::json;
use stridelabs_auth::test_support::{TestClaims, TestKey};

use super::*;

pub const CLI_CLIENT: &str = "parcel-cli";
pub const BOTH: &str = "openid parcel:read parcel:write";

pub fn cli() -> CliConfig {
    CliConfig {
        client_id: CLI_CLIENT.into(),
        audience: API_RESOURCE.into(),
        scopes: "openid offline_access parcel:read parcel:write".into(),
        revokes_one: true,
    }
}

/// Set the mock provider up as slauth is: trusted to vouch for an email, and
/// with command-line sign-in.
pub fn cli_provider(config: &mut Config) {
    config.providers[0].trust_email = true;
    config.providers[0].cli = Some(cli());
}

/// A good command-line token's claims.
pub fn claims(issuer: &str, sub: &str) -> TestClaims {
    TestClaims::new(issuer, API_RESOURCE)
        .subject(sub)
        .email(format!("{sub}@example.com"))
        .claim("client_id", json!(CLI_CLIENT))
        .claim("scope", json!(BOTH))
        .expires_in(300)
}

pub fn mint(claims: &TestClaims) -> String {
    TestKey::primary().mint_with_typ(Some("at+jwt"), &claims.build())
}

/// `person`'s command-line token.
pub fn cli_token(app: &TestApp, person: &Person) -> String {
    mint(&claims(&app.idp.uri(), &person.sub).email(&person.email))
}

/// The token a connector of `person`'s has for `/mcp`.
pub fn connector_token(app: &TestApp, person: &Person) -> String {
    mint(
        &claims(&app.idp.uri(), &person.sub)
            .email(&person.email)
            .claim("aud", json!(format!("{APP_ORIGIN}/mcp")))
            .claim("client_id", json!("parcel-claude")),
    )
}
