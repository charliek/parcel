//! One sign-in provider at runtime: its settings, and the OpenID Connect
//! client that signs people in there.
//!
//! The protocol (discovery, PKCE, the code exchange, the ID token's checks)
//! is `stridelabs-login`'s. What is parcel's own is who may sign in
//! (`http::auth`) and naming the settings to look at when a provider refuses
//! parcel itself. Provider tokens are used once and dropped.

use stridelabs_login::web::{WebError, WebSignIn};

use super::bearer::CliVerifier;
use crate::config::ProviderConfig;

/// A configured provider. Built once: `web` caches the provider's discovery
/// document and keys, and `cli` the keys again, for access tokens.
pub struct Provider {
    pub config: ProviderConfig,
    pub web: WebSignIn,
    /// Present when `config.cli` is.
    pub cli: Option<CliVerifier>,
}

impl Provider {
    /// `callback_url` is where this provider sends people back
    /// ([`crate::config::Config::auth_callback_url`]). `http` must not follow
    /// redirects.
    ///
    /// # Panics
    /// On settings `Config::from_lookup` would have refused.
    pub fn new(config: ProviderConfig, callback_url: String, http: reqwest::Client) -> Self {
        let client = config
            .web_client(callback_url)
            .unwrap_or_else(|(setting, e)| panic!("{}: {e}", config.env_var(setting)));
        let cli = config
            .cli
            .as_ref()
            .map(|cli| CliVerifier::new(&config, cli, http.clone()));
        Self {
            config,
            web: WebSignIn::new(client, http),
            cli,
        }
    }

    /// `err` for the log. Its own text holds no token, code or secret; what a
    /// refused client means is said in the names of parcel's settings.
    pub fn explain(&self, err: &WebError) -> String {
        match err {
            WebError::ClientRefused(_) => format!("invalid_client: {}", self.client_refused()),
            _ => err.to_string(),
        }
    }

    /// What to check when the provider refuses this client
    /// (`invalid_client`); its answer never says which it was.
    fn client_refused(&self) -> String {
        let c = &self.config;
        let key = c.env_var("CLIENT_KEY");
        let secret = c.env_var("CLIENT_SECRET");
        match (&c.client_key, &c.client_secret) {
            (Some(signer), _) => format!(
                "check {key}: its key id {} must be registered for client {:?} at {}; \
                 then check this host's clock",
                signer.thumbprint(),
                c.client_id,
                c.issuer,
            ),
            (None, Some(_)) => format!("check {secret}"),
            (None, None) => format!(
                "client {:?} is unknown there, or must authenticate and neither {key} nor \
                 {secret} is set",
                c.client_id,
            ),
        }
    }
}
