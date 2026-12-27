//! A sign-in provider and the Parcel server that trusts it, both stand-ins.
//!
//! The provider does what the command line needs and lets a test say how it
//! misbehaves. It is not a strict one: that a code is used once, with its PKCE
//! verifier and at its redirect address, is held by the functional suite's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::Url;
use serde_json::{json, Value};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{error_body, limits, server_info};

pub const EMAIL: &str = "ada@example.com";

/// What `/me` says of the person who signs in here.
pub fn person() -> Value {
    json!({
        "id": "u1", "email": EMAIL, "name": "Ada", "limits": limits(),
        "usage": {"parcel_count": 0, "version_count": 0, "stored_bytes": 0},
    })
}

pub struct State {
    pub issuer: String,
    /// Whether it lists the device grant, and whether it lets this client use it.
    pub offers_codes: bool,
    pub refuses_codes: bool,
    /// Whether the person has yet to approve a code. If not, they do at once.
    pub holds_codes: bool,
    /// Whether it knows the server as a `resource`. If not, it refuses one that
    /// is named, and like slauth gives a token when none is.
    pub knows_resource: bool,
    /// Whether it ends a sign-in when asked to. If not, it is an outage there.
    pub ends_sign_ins: bool,
    /// How long an access token says it lives. Below a minute, every command
    /// finds it due for a refresh.
    pub life: u64,
    /// How many seconds ago the password was given.
    pub password_age: u64,
    /// How long it takes to say where its endpoints are.
    pub discovery_delay: Duration,
    /// How long the tokens are on their way.
    pub token_delay: Duration,
    /// How long it takes to end a sign-in.
    pub ending_delay: Duration,
    /// What the token endpoint answers instead of doing its work.
    pub token_answer: Option<(u16, Value)>,
    /// What `/me` answers instead of the person.
    pub me_answer: Option<(u16, Value)>,
    /// Access tokens the server takes, though the provider issued more.
    pub accepted: Vec<String>,
    /// Refresh tokens that still work.
    refresh: Vec<String>,
    codes: HashMap<String, HashMap<String, String>>,
    /// Refresh tokens that worked until they were revoked.
    pub revoked: Vec<String>,
    /// Every code and token issued, for looking for them where they don't belong.
    pub secrets: Vec<String>,
    /// `<endpoint> <grant type>` of each request.
    pub asked: Vec<String>,
    count: usize,
}

impl State {
    fn secret(&mut self, kind: &str) -> String {
        self.count += 1;
        let secret = format!("{kind}-canary-{}", self.count);
        self.secrets.push(secret.clone());
        secret
    }

    pub fn refreshes(&self) -> usize {
        self.asked
            .iter()
            .filter(|a| a.contains("refresh_token"))
            .count()
    }

    fn tokens(&mut self, nonce: Option<&str>) -> ResponseTemplate {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (access, refresh) = (self.secret("at"), self.secret("rt"));
        self.accepted.push(access.clone());
        self.refresh.push(refresh.clone());
        let claims = json!({
            "iss": self.issuer, "aud": "parcel-cli", "sub": "u-1", "email": EMAIL,
            "name": "Ada",
            "iat": now, "exp": now + 300, "auth_time": now - self.password_age, "nonce": nonce,
        });
        let id_token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        self.secrets.push(id_token.clone());
        let tokens = json!({
            "access_token": access, "refresh_token": refresh, "id_token": id_token,
            "token_type": "Bearer", "expires_in": self.life,
        });
        ResponseTemplate::new(200)
            .set_body_json(tokens)
            .set_delay(self.token_delay)
    }

    fn token(&mut self, form: &HashMap<String, String>) -> ResponseTemplate {
        let refuse = |error: &str| {
            let why = "a sentence of the provider's";
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": error, "error_description": why}))
        };
        self.asked.push(format!("token {}", form["grant_type"]));
        if let Some((status, body)) = &self.token_answer {
            return ResponseTemplate::new(*status).set_body_json(body);
        }
        match form["grant_type"].as_str() {
            "refresh_token" => {
                let held = self
                    .refresh
                    .iter()
                    .position(|t| *t == form["refresh_token"]);
                let Some(at) = held else {
                    return refuse("invalid_grant");
                };
                self.refresh.remove(at);
                self.tokens(None)
            }
            "authorization_code" => match self.codes.remove(&form["code"]) {
                Some(asked) => self.tokens(Some(&asked["nonce"])),
                None => refuse("invalid_grant"),
            },
            _ if self.holds_codes => refuse("authorization_pending"),
            _ => self.tokens(None),
        }
    }
}

pub struct Provider {
    state: Arc<Mutex<State>>,
    server: MockServer,
    parcel: MockServer,
}

fn form(request: &Request) -> HashMap<String, String> {
    let query = String::from_utf8(request.body.clone()).unwrap();
    let url = Url::parse(&format!("http://x/?{query}")).unwrap();
    url.query_pairs().into_owned().collect()
}

impl Provider {
    pub async fn start() -> Self {
        let (server, parcel) = (MockServer::start().await, MockServer::start().await);
        let state = Arc::new(Mutex::new(State {
            issuer: server.uri(),
            offers_codes: false,
            refuses_codes: false,
            holds_codes: false,
            knows_resource: true,
            ends_sign_ins: true,
            life: 900,
            password_age: 0,
            discovery_delay: Duration::ZERO,
            token_delay: Duration::ZERO,
            ending_delay: Duration::ZERO,
            token_answer: None,
            me_answer: None,
            accepted: Vec::new(),
            refresh: Vec::new(),
            codes: HashMap::new(),
            revoked: Vec::new(),
            secrets: Vec::new(),
            asked: Vec::new(),
            count: 0,
        }));
        let answer = |verb: &str, at: &str, with: fn(&mut State, &Request) -> ResponseTemplate| {
            let state = state.clone();
            Mock::given(method(verb))
                .and(path(at))
                .respond_with(move |request: &Request| with(&mut state.lock().unwrap(), request))
        };
        for mock in [
            answer("GET", "/.well-known/openid-configuration", |state, _| {
                state.asked.push("discovery".into());
                let at = |path: &str| format!("{}/{path}", state.issuer);
                let mut document = json!({
                    "issuer": state.issuer,
                    "authorization_endpoint": at("authorize"),
                    "token_endpoint": at("token"),
                    "revocation_endpoint": at("revoke"),
                });
                if state.offers_codes {
                    document["device_authorization_endpoint"] = json!(at("device"));
                }
                ResponseTemplate::new(200)
                    .set_body_json(document)
                    .set_delay(state.discovery_delay)
            }),
            answer("POST", "/token", |state, request| {
                state.token(&form(request))
            }),
            answer("POST", "/revoke", |state, request| {
                state.asked.push("revoke".into());
                if !state.ends_sign_ins {
                    return ResponseTemplate::new(503);
                }
                // Any other token is a 200 too, and nothing ends (RFC 7009).
                let token = &form(request)["token"];
                if let Some(at) = state.refresh.iter().position(|t| t == token) {
                    let ended = state.refresh.remove(at);
                    state.revoked.push(ended);
                }
                ResponseTemplate::new(200).set_delay(state.ending_delay)
            }),
            answer("POST", "/device", |state, request| {
                state.asked.push("device".into());
                if !state.knows_resource && form(request).contains_key("resource") {
                    return ResponseTemplate::new(400)
                        .set_body_json(json!({"error": "invalid_target"}));
                }
                if state.refuses_codes {
                    return ResponseTemplate::new(400)
                        .set_body_json(json!({"error": "unauthorized_client"}));
                }
                ResponseTemplate::new(200).set_body_json(json!({
                    "device_code": state.secret("dc"), "user_code": "WDJB-MJHT",
                    "verification_uri": format!("{}/device", state.issuer),
                    "expires_in": 60, "interval": 1,
                }))
            }),
        ] {
            mock.mount(&server).await;
        }
        let provider = Provider {
            state,
            server,
            parcel,
        };
        let info = provider.info();
        Mock::given(method("GET"))
            .and(path("/api/v1/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(info))
            .mount(&provider.parcel)
            .await;
        let state = provider.state.clone();
        let me = move |request: &Request| {
            let state = state.lock().unwrap();
            if let Some((status, body)) = &state.me_answer {
                return ResponseTemplate::new(*status).set_body_json(body);
            }
            if !state
                .accepted
                .contains(&bearer(request).unwrap_or_default())
            {
                return ResponseTemplate::new(401)
                    .set_body_json(error_body("not accepted", "Unauthorized"));
            }
            ResponseTemplate::new(200).set_body_json(person())
        };
        let me = Mock::given(method("GET"))
            .and(path("/api/v1/me"))
            .respond_with(me);
        me.mount(&provider.parcel).await;
        provider
    }

    /// The Parcel server, for a test to add to.
    pub fn parcel(&self) -> &MockServer {
        &self.parcel
    }

    /// The state, for a server of a test's own.
    pub fn shared(&self) -> Arc<Mutex<State>> {
        self.state.clone()
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The server's `/info`, with this provider for the command line.
    pub fn info(&self) -> Value {
        let server = self.parcel.uri();
        let mut info = server_info(&server, limits());
        info["features"] = json!(["cli-sign-in"]);
        info["auth"]["providers"] = json!([{
            "id": "test", "label": "Test", "cli": {
                "issuer": self.server.uri(), "client_id": "parcel-cli",
                "scopes": "openid offline_access email parcel:read parcel:write",
                "resource": format!("{server}/api"), "revokes_one": true,
            },
        }]);
        info
    }

    /// Have the server say `info` of itself from now on.
    pub async fn say(&self, info: Value) {
        Mock::given(method("GET"))
            .and(path("/api/v1/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(info))
            .with_priority(1)
            .mount(&self.parcel)
            .await;
    }

    /// Sign in at `authorize`, as a browser would: the address it ends on.
    pub fn browse(&self, authorize: &str) -> String {
        let asked: HashMap<String, String> = Url::parse(authorize)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let mut state = self.state();
        let mut back = Url::parse(&asked["redirect_uri"]).unwrap();
        if !state.knows_resource && asked.contains_key("resource") {
            back.query_pairs_mut()
                .append_pair("error", "invalid_target")
                .append_pair("state", &asked["state"]);
            return back.into();
        }
        let code = state.secret("code");
        back.query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &asked["state"]);
        state.codes.insert(code, asked);
        back.into()
    }

    /// Everything at the provider is an outage from now on.
    pub async fn go_away(&self) {
        self.server.reset().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&self.server)
            .await;
    }

    /// No code or token that was ever issued is in `text`.
    #[track_caller]
    pub fn assert_silent(&self, text: &str) {
        for secret in &self.state().secrets {
            assert!(!text.contains(secret), "{secret} in:\n{text}");
        }
    }
}

pub fn bearer(request: &Request) -> Option<String> {
    let header = request.headers.get("authorization")?.to_str().unwrap();
    Some(header.strip_prefix("Bearer ").unwrap().to_string())
}
