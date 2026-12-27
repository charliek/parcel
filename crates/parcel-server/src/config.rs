//! Application configuration, loaded from the environment (12-factor).
//!
//! Env var names and defaults are an operator contract: renaming one is a
//! deploy-breaking change. Every value is read through [`Config::from_lookup`],
//! an injectable lookup, so tests exercise parsing without mutating the
//! process environment. `.env` is loaded by the binary (dotenvy) before this
//! runs.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, Result};
use parcel_types::Limits;
use stridelabs_auth::{AssertionSigner, ClaimChecks};
use stridelabs_config::validate::Errors;
use stridelabs_login::web::{ClientAuth, WebClient};
use stridelabs_login::ConfigError;
pub use stridelabs_observability::LogFormat;
use url::{Host, Url};

use crate::auth::SCOPE_READ;

/// Deployment environment. Gates the dev-auth guard, Swagger UI, log format
/// defaults and the content-signing-key requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEnv {
    Development,
    Production,
}

impl AppEnv {
    pub fn as_str(self) -> &'static str {
        match self {
            AppEnv::Development => "development",
            AppEnv::Production => "production",
        }
    }
}

/// How API requests are authenticated.
///
/// `Dev` is a local-only bypass that treats every request without a parcel
/// token as a fixed user. It is OFF by default and refused when
/// `APP_ENV=production`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    /// People sign in through the configured OIDC providers.
    Oidc,
    Dev,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMode::Oidc => "oidc",
            AuthMode::Dev => "dev",
        }
    }
}

/// A value that must never reach logs (`Debug` prints a placeholder).
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// One OIDC provider people can sign in with (`AUTH_<ID>_*`).
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// `[a-z][a-z0-9]{0,31}`; stored with each identity, so renaming one
    /// relinks its users by email on their next sign-in.
    pub id: String,
    pub label: String,
    /// Exactly as the provider's discovery document states it.
    pub issuer: String,
    pub client_id: String,
    /// Absent: a public client (PKCE only), as slauth's `parcel` client is.
    pub client_secret: Option<Secret>,
    /// Signs the code exchange (`private_key_jwt`, RFC 7523), for this
    /// `client_id` at this `issuer`. Never set together with
    /// `client_secret`. Absent: the exchange is not signed. slauth ignores
    /// the assertion until it registers the client as confidential.
    pub client_key: Option<AssertionSigner>,
    /// Lowercase email domains this provider may sign in; empty = any.
    pub allowed_domains: Vec<String>,
    /// Accept emails the provider doesn't mark `email_verified`.
    pub trust_email: bool,
    pub scopes: String,
    /// Signing out of Parcel also signs out of the provider (its
    /// `end_session_endpoint`). Off by default: leaving Parcel shouldn't end
    /// someone's company-wide SSO session. On for `slauth`.
    pub provider_logout: bool,
    /// RFC 8707 `resource` sent with the authorization request, naming
    /// Parcel's API to the provider (slauth's `api.resources` entry for this
    /// environment). Off unless set: most providers don't know the
    /// parameter, and slauth answers a value it doesn't know with a bare
    /// JSON 400, not a redirect back here.
    pub resource: Option<String>,
    /// Command-line sign-in here; `None`: off, and the API takes none of this
    /// provider's access tokens.
    pub cli: Option<CliConfig>,
}

/// Command-line sign-in at a provider (`AUTH_<ID>_CLI_*`): the client
/// `parcel login` signs in as, and which of its access tokens the API takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliConfig {
    /// A public client of its own, never the web app's: the API tells the two
    /// apart by it.
    pub client_id: String,
    /// The `aud` a token must carry.
    pub audience: String,
    /// What the command line asks for (space-separated).
    pub scopes: String,
    /// Revoking a sign-in here ends that one alone, not every sign-in of the
    /// person at this client.
    pub revokes_one: bool,
}

impl ProviderConfig {
    /// The variable that sets `suffix` for this provider (`AUTH_<ID>_…`).
    pub fn env_var(&self, suffix: &str) -> String {
        provider_var(&self.id, suffix)
    }

    /// Parcel's registration at this provider, for the shared sign-in client;
    /// or the suffix of the setting that can't be right, and why.
    pub fn web_client(
        &self,
        callback_url: String,
    ) -> Result<WebClient, (&'static str, ConfigError)> {
        let build = || {
            let auth = match (&self.client_key, &self.client_secret) {
                (Some(signer), _) => ClientAuth::Assertion(signer.clone()),
                (None, Some(secret)) => {
                    ClientAuth::Secret(stridelabs_login::Secret::new(&secret.0))
                }
                (None, None) => ClientAuth::Public,
            };
            let client = WebClient::new(&self.issuer, &self.client_id, callback_url, &self.scopes)?
                .with_auth(auth)?
                // Some providers put the email only in `userinfo`.
                .with_userinfo()
                .with_app_name(&crate::auth::APP_NAME);
            match &self.resource {
                Some(resource) => client.with_resource(resource),
                None => Ok(client),
            }
        };
        build().map_err(|e: ConfigError| {
            let setting = match e {
                ConfigError::ClientId => "CLIENT_ID",
                ConfigError::Scope => "SCOPES",
                ConfigError::Resource => "RESOURCE",
                ConfigError::ClientKey { .. } => "CLIENT_KEY",
                ConfigError::ClientSecret => "CLIENT_SECRET",
                // The callback address is parcel's own and always a URL.
                _ => "ISSUER",
            };
            (setting, e)
        })
    }

    /// `checks` with the signature types this provider's access tokens may
    /// have, for the API and `/mcp` alike. RS256, which is all the library
    /// takes. When it takes ML-DSA-44 as well, that is for the provider `slauth`
    /// alone and is turned on here: the configured provider decides, never the
    /// token.
    pub fn with_signature_types(&self, checks: ClaimChecks) -> ClaimChecks {
        checks
    }

    pub fn allows_domain(&self, domain: &str) -> bool {
        self.allowed_domains.is_empty() || self.allowed_domains.iter().any(|d| d == domain)
    }
}

/// Where blob bytes live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobBackend {
    /// A local directory (development default).
    Fs { root: String },
    /// A Google Cloud Storage bucket. `emulator_host` points at
    /// fake-gcs-server locally (`STORAGE_EMULATOR_HOST`).
    Gcs {
        bucket: String,
        prefix: String,
        emulator_host: Option<String>,
        /// Base64 service-account JSON. Absent on Cloud Run, where the
        /// runtime service account's token comes from the metadata server.
        /// A [`Secret`], so a `Debug` of the config never prints the key.
        credentials_b64: Option<Secret>,
    },
    /// Process memory. Tests only — nothing survives a restart.
    Memory,
}

/// Fully resolved configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub app_env: AppEnv,
    pub bind_addr: SocketAddr,
    pub log_format: LogFormat,
    pub database_url: String,

    /// The SPA + API origin, e.g. `https://parcel.stridelabs.ai`.
    pub app_origin: Url,
    /// The sandboxed user-content origin, e.g. `https://parcelcontent.stridelabs.ai`.
    pub content_origin: Url,
    /// HMAC key for content capability tokens.
    pub content_signing_key: Vec<u8>,
    pub content_token_ttl: Duration,
    /// Other apps that may show parcels in a frame, each as the exact origin a
    /// browser sends (`https://host[:port]`). Empty: none.
    pub embed_origins: Vec<String>,

    pub auth_mode: AuthMode,
    pub dev_auth_email: String,
    pub dev_auth_name: String,
    /// In `AUTH_PROVIDERS` order (the sign-in page's order).
    pub providers: Vec<ProviderConfig>,
    /// How long a web session lasts before the provider is asked again.
    pub session_ttl: Duration,
    /// API tokens stop working when their owner's last web sign-in is older
    /// than this; `None` = never.
    pub token_login_max_age: Option<Duration>,
    /// Whether parcels may be public. When false, stored `public` parcels
    /// behave and report as `internal`.
    pub allow_public: bool,

    pub blob_backend: BlobBackend,
    /// In-memory cache of blob bytes for the content server (immutable,
    /// content-addressed, so never stale).
    pub blob_cache_max_bytes: u64,

    pub limits: Limits,
    pub max_concurrent_uploads: usize,

    /// Built SPA to serve (with index.html fallback); `None` in dev, where
    /// Vite serves the app.
    pub static_dir: Option<String>,

    pub gc_interval: Duration,
    pub gc_grace: Duration,

    /// Apply migrations at boot. Production turns this off and runs
    /// `parcel-server migrate` as a job on Neon's direct (non-pooled) URL.
    pub run_migrations: bool,

    /// The MCP server at `<app origin>/mcp`; `None` when off.
    pub mcp: Option<McpConfig>,
}

/// The MCP server: which provider's access tokens it accepts. Those tokens
/// are minted for the MCP resource (`aud` = `<app origin>/mcp`), never the
/// web client, so they work nowhere else in the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConfig {
    /// A configured provider's id (`PARCEL_MCP_PROVIDER`, default `slauth`).
    pub provider: String,
    /// That provider's issuer.
    pub issuer: String,
    /// Where its signing keys are (`PARCEL_MCP_JWKS_URL`, default
    /// `<issuer>/.well-known/jwks.json`, which is slauth's).
    pub jwks_url: String,
}

/// The RFC 7638 thumbprint of `dev/slauth/parcel-client-key.pem`, the
/// committed local key. Anyone can sign with it, so production refuses it.
pub const LOCAL_CLIENT_KEY_THUMBPRINT: &str = "6j887ls5AY8Kc2y344UQuxC7x-dJjhjxObRZIRbqNqg";

pub const DEFAULT_SCOPES: &str = "openid email profile";

/// What the command line asks for unless `AUTH_<ID>_CLI_SCOPES` says otherwise:
/// `offline_access` to stay signed in, the last two to read and change parcels.
pub const DEFAULT_CLI_SCOPES: &str = "openid offline_access email profile parcel:read parcel:write";

const DEV_SIGNING_KEY: &str = "parcel-dev-content-signing-key-not-for-production";

const MIB: i64 = 1024 * 1024;

impl Default for Config {
    /// Development defaults — what a fresh checkout runs with under prox.
    /// Tests build on this directly so they never depend on process env.
    fn default() -> Self {
        Self {
            app_env: AppEnv::Development,
            bind_addr: "0.0.0.0:8106".parse().expect("valid default bind addr"),
            log_format: LogFormat::Text,
            database_url: "postgres://postgres:localdev@localhost:5439/parcel".into(),
            app_origin: Url::parse("https://parcel.local.stridelabs.ai").expect("valid url"),
            content_origin: Url::parse("https://parcelcontent.local.stridelabs.ai")
                .expect("valid url"),
            content_signing_key: DEV_SIGNING_KEY.as_bytes().to_vec(),
            content_token_ttl: Duration::from_secs(12 * 3600),
            embed_origins: Vec::new(),
            auth_mode: AuthMode::Oidc,
            dev_auth_email: "dev@example.com".into(),
            dev_auth_name: "Dev User".into(),
            providers: vec![ProviderConfig {
                id: "slauth".into(),
                label: "slauth".into(),
                issuer: "https://auth.local.stridelabs.ai".into(),
                client_id: "parcel".into(),
                client_secret: None,
                client_key: None,
                allowed_domains: Vec::new(),
                trust_email: true,
                scopes: DEFAULT_SCOPES.into(),
                provider_logout: true,
                resource: None,
                cli: None,
            }],
            session_ttl: Duration::from_secs(7 * 24 * 3600),
            token_login_max_age: Some(Duration::from_secs(30 * 24 * 3600)),
            allow_public: true,
            blob_backend: BlobBackend::Fs {
                root: "./data/blobs".into(),
            },
            blob_cache_max_bytes: 128 * 1024 * 1024,
            limits: Limits {
                max_entry_bytes: 16 * MIB,
                max_file_bytes: 15 * MIB,
                max_upload_bytes: 64 * MIB,
                max_files_per_upload: 256,
                max_files_per_version: 512,
                max_version_bytes: 256 * MIB,
                user_quota_bytes: 2048 * MIB,
                max_data_bytes: 10 * MIB,
                max_data_value_bytes: 256 * 1024,
            },
            max_concurrent_uploads: 8,
            static_dir: None,
            gc_interval: Duration::from_secs(3600),
            gc_grace: Duration::from_secs(3600),
            run_migrations: true,
            mcp: None,
        }
    }
}

/// Reads one variable, treating empty as unset (the `stridelabs_config::env_or`
/// rule: an unfilled compose/k8s/.env entry is "not set", not "set to empty").
struct Lookup<F: Fn(&str) -> Option<String>>(F);

impl<F: Fn(&str) -> Option<String>> Lookup<F> {
    fn get(&self, key: &str) -> Option<String> {
        (self.0)(key).filter(|v| !v.trim().is_empty())
    }

    fn or(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or_else(|| default.to_string())
    }

    /// Parse `key` when set, recording a validation error (and keeping the
    /// default) when it doesn't parse — so a bad config reports every problem
    /// at once instead of the first.
    fn parse<T: std::str::FromStr>(&self, key: &str, default: T, errs: &mut Errors) -> T
    where
        T::Err: std::fmt::Display,
    {
        match self.get(key) {
            Some(raw) => match raw.trim().parse::<T>() {
                Ok(v) => v,
                Err(e) => {
                    errs.push(key, e.to_string());
                    default
                }
            },
            None => default,
        }
    }
}

impl Config {
    /// Load from the process environment.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Load from an arbitrary lookup (tests pass a map).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let env = Lookup(get);
        let d = Config::default();
        let mut errs = Errors::new();

        let app_env = match env
            .or("APP_ENV", "development")
            .to_ascii_lowercase()
            .as_str()
        {
            "production" | "prod" => AppEnv::Production,
            "development" | "dev" => AppEnv::Development,
            other => {
                errs.push(
                    "APP_ENV",
                    format!("expected development|production, got {other:?}"),
                );
                AppEnv::Development
            }
        };

        // Text locally, JSON wherever a log aggregator is listening. `cloud`
        // is for Google Cloud Logging, which reads a line's level only from
        // `severity`; the Cloud Run manifests set it.
        let default_format = match app_env {
            AppEnv::Development => "text",
            AppEnv::Production => "json",
        };
        let log_format = match env
            .or("LOG_FORMAT", default_format)
            .to_ascii_lowercase()
            .as_str()
        {
            "json" => LogFormat::Json,
            "text" => LogFormat::Text,
            "cloud" => LogFormat::Cloud,
            other => {
                errs.push(
                    "LOG_FORMAT",
                    format!("expected text|json|cloud, got {other:?}"),
                );
                LogFormat::Text
            }
        };

        // `slauth` was the only mode before providers became configurable.
        let auth_mode = match env.or("AUTH_MODE", "oidc").to_ascii_lowercase().as_str() {
            "oidc" | "slauth" => AuthMode::Oidc,
            "dev" => AuthMode::Dev,
            other => {
                errs.push("AUTH_MODE", format!("expected oidc|dev, got {other:?}"));
                AuthMode::Oidc
            }
        };
        if auth_mode == AuthMode::Dev && app_env == AppEnv::Production {
            errs.push(
                "AUTH_MODE",
                "AUTH_MODE=dev is forbidden when APP_ENV=production; use AUTH_MODE=oidc",
            );
        }
        let app_origin = parse_origin(&env, "PARCEL_APP_ORIGIN", &d.app_origin, &mut errs);
        let providers = parse_providers(&env, app_env, auth_mode, &app_origin, &mut errs);
        let token_login_max_age_days: u64 = env.parse(
            "PARCEL_TOKEN_LOGIN_MAX_AGE_DAYS",
            d.token_login_max_age.map_or(0, |a| a.as_secs() / 86400),
            &mut errs,
        );

        // Cloud Run injects PORT; an explicit BIND_ADDR wins over it.
        let bind_addr = match (env.get("BIND_ADDR"), env.get("PORT")) {
            (Some(addr), _) => addr.parse().unwrap_or_else(|e| {
                errs.push("BIND_ADDR", format!("{e}"));
                d.bind_addr
            }),
            (None, Some(port)) => match port.parse::<u16>() {
                Ok(p) => SocketAddr::from(([0, 0, 0, 0], p)),
                Err(e) => {
                    errs.push("PORT", e.to_string());
                    d.bind_addr
                }
            },
            (None, None) => d.bind_addr,
        };

        let content_origin =
            parse_origin(&env, "PARCEL_CONTENT_ORIGIN", &d.content_origin, &mut errs);
        if app_origin.host_str() == content_origin.host_str()
            && app_origin.port_or_known_default() == content_origin.port_or_known_default()
        {
            errs.push(
                "PARCEL_CONTENT_ORIGIN",
                "must differ from PARCEL_APP_ORIGIN: user content is never served from the app origin",
            );
        }
        let embed_origins =
            parse_embed_origins(&env, app_env, &app_origin, &content_origin, &mut errs);

        let content_signing_key = match env.get("PARCEL_CONTENT_SIGNING_KEY") {
            Some(key) if key.len() >= 32 => key.into_bytes(),
            Some(_) => {
                errs.push(
                    "PARCEL_CONTENT_SIGNING_KEY",
                    "must be at least 32 characters",
                );
                d.content_signing_key.clone()
            }
            None if app_env == AppEnv::Production => {
                errs.push(
                    "PARCEL_CONTENT_SIGNING_KEY",
                    "is required when APP_ENV=production",
                );
                d.content_signing_key.clone()
            }
            None => d.content_signing_key.clone(),
        };

        let content_token_ttl = Duration::from_secs(env.parse(
            "PARCEL_CONTENT_TOKEN_TTL_SECS",
            d.content_token_ttl.as_secs(),
            &mut errs,
        ));

        let blob_backend = match env.or("BLOB_BACKEND", "fs").to_ascii_lowercase().as_str() {
            "fs" => BlobBackend::Fs {
                root: env.or("BLOB_FS_ROOT", "./data/blobs"),
            },
            "gcs" => {
                let bucket = env.get("GCS_BUCKET").unwrap_or_else(|| {
                    errs.push("GCS_BUCKET", "is required when BLOB_BACKEND=gcs");
                    String::new()
                });
                BlobBackend::Gcs {
                    bucket,
                    prefix: env.or("GCS_PREFIX", ""),
                    emulator_host: env.get("STORAGE_EMULATOR_HOST"),
                    credentials_b64: env.get("GOOGLE_CREDENTIALS").map(Secret),
                }
            }
            "memory" => BlobBackend::Memory,
            other => {
                errs.push(
                    "BLOB_BACKEND",
                    format!("expected fs|gcs|memory, got {other:?}"),
                );
                d.blob_backend.clone()
            }
        };

        let l = &d.limits;
        let limits = Limits {
            max_entry_bytes: env.parse("PARCEL_MAX_ENTRY_BYTES", l.max_entry_bytes, &mut errs),
            max_file_bytes: env.parse("PARCEL_MAX_FILE_BYTES", l.max_file_bytes, &mut errs),
            max_upload_bytes: env.parse("PARCEL_MAX_UPLOAD_BYTES", l.max_upload_bytes, &mut errs),
            max_files_per_upload: env.parse(
                "PARCEL_MAX_FILES_PER_UPLOAD",
                l.max_files_per_upload,
                &mut errs,
            ),
            max_files_per_version: env.parse(
                "PARCEL_MAX_FILES_PER_VERSION",
                l.max_files_per_version,
                &mut errs,
            ),
            max_version_bytes: env.parse(
                "PARCEL_MAX_VERSION_BYTES",
                l.max_version_bytes,
                &mut errs,
            ),
            user_quota_bytes: env.parse("PARCEL_USER_QUOTA_BYTES", l.user_quota_bytes, &mut errs),
            max_data_bytes: env.parse("PARCEL_MAX_DATA_BYTES", l.max_data_bytes, &mut errs),
            max_data_value_bytes: env.parse(
                "PARCEL_MAX_DATA_VALUE_BYTES",
                l.max_data_value_bytes,
                &mut errs,
            ),
        };
        validate_limits(&limits, &mut errs);
        let mcp = parse_mcp(&env, auth_mode, &providers, &app_origin, &mut errs);

        let config = Config {
            app_env,
            bind_addr,
            log_format,
            database_url: env.or("DATABASE_URL", &d.database_url),
            app_origin,
            content_origin,
            content_signing_key,
            content_token_ttl,
            embed_origins,
            auth_mode,
            dev_auth_email: env.or("DEV_AUTH_EMAIL", &d.dev_auth_email),
            dev_auth_name: env.or("DEV_AUTH_NAME", &d.dev_auth_name),
            providers,
            session_ttl: Duration::from_secs(env.parse(
                "PARCEL_SESSION_TTL_SECS",
                d.session_ttl.as_secs(),
                &mut errs,
            )),
            token_login_max_age: (token_login_max_age_days > 0)
                .then(|| Duration::from_secs(token_login_max_age_days.saturating_mul(86400))),
            allow_public: env.parse("PARCEL_ALLOW_PUBLIC", d.allow_public, &mut errs),
            blob_backend,
            blob_cache_max_bytes: env.parse(
                "BLOB_CACHE_MAX_BYTES",
                d.blob_cache_max_bytes,
                &mut errs,
            ),
            limits,
            max_concurrent_uploads: env.parse(
                "PARCEL_MAX_CONCURRENT_UPLOADS",
                d.max_concurrent_uploads,
                &mut errs,
            ),
            static_dir: env.get("PARCEL_STATIC_DIR"),
            gc_interval: Duration::from_secs(env.parse(
                "PARCEL_GC_INTERVAL_SECS",
                d.gc_interval.as_secs(),
                &mut errs,
            )),
            gc_grace: Duration::from_secs(env.parse(
                "PARCEL_GC_GRACE_SECS",
                d.gc_grace.as_secs(),
                &mut errs,
            )),
            run_migrations: env.parse("RUN_MIGRATIONS", d.run_migrations, &mut errs),
            mcp,
        };

        errs.into_result().map_err(|list| {
            let lines: Vec<String> = list
                .iter()
                .map(|e| format!("  {}: {}", e.location, e.message))
                .collect();
            anyhow!("invalid configuration:\n{}", lines.join("\n"))
        })?;
        Ok(config)
    }

    /// The origin string the SPA and CORS-free checks compare against
    /// (`https://host[:port]`, no trailing slash).
    pub fn app_origin_str(&self) -> String {
        origin_string(&self.app_origin)
    }

    pub fn content_origin_str(&self) -> String {
        origin_string(&self.content_origin)
    }

    /// Who may show a parcel in a frame, for a `frame-ancestors` policy: the
    /// app, then the origins the operator named. Nothing else writes that list.
    pub fn frame_ancestors(&self) -> String {
        let mut list = self.app_origin_str();
        for origin in &self.embed_origins {
            list.push(' ');
            list.push_str(origin);
        }
        list
    }

    /// The viewer URL for a parcel in the web app.
    pub fn viewer_url(&self, parcel_id: &str) -> String {
        format!("{}/p/{parcel_id}", self.app_origin_str())
    }

    /// The URL to show for a parcel: `<app>/@<handle>/<slug>` when it has a
    /// slug (and its owner a handle), else the viewer URL. Handles and
    /// slugs are URL-safe by construction (`parcel_types::slugs`).
    pub fn canonical_url(
        &self,
        parcel_id: &str,
        handle: Option<&str>,
        slug: Option<&str>,
    ) -> String {
        match (handle, slug) {
            (Some(handle), Some(slug)) => format!("{}/@{handle}/{slug}", self.app_origin_str()),
            _ => self.viewer_url(parcel_id),
        }
    }

    /// Where `provider` sends people back after sign-in: `/auth/callback` for
    /// the first in `AUTH_PROVIDERS`, `/auth/callback/<id>` for each further
    /// one. Were the address shared, a provider that doesn't say it is the one
    /// answering could have another's code sent to itself (RFC 9700 §4.4).
    pub fn auth_callback_url(&self, provider: &str) -> String {
        let first = self.providers.first().is_some_and(|p| p.id == provider);
        callback_url(&self.app_origin, provider, first)
    }

    /// The MCP server's canonical resource URL: its address, and the
    /// audience its tokens must carry.
    pub fn mcp_resource_url(&self) -> String {
        mcp_resource(&self.app_origin)
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// Whether some configured provider could sign in an address at
    /// `domain` (always true in dev mode).
    pub fn domain_can_sign_in(&self, domain: &str) -> bool {
        self.auth_mode == AuthMode::Dev || self.providers.iter().any(|p| p.allows_domain(domain))
    }

    /// The key for one kind of signed cookie, derived from the content
    /// signing key with a per-purpose label, so there is one secret to
    /// manage and a value signed for one purpose never verifies as another.
    pub fn cookie_key(&self, purpose: &str) -> Vec<u8> {
        use hmac::{Hmac, KeyInit, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.content_signing_key)
            .expect("HMAC accepts keys of any length");
        mac.update(b"parcel-cookie-v1:");
        mac.update(purpose.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }
}

/// `PARCEL_MCP_ENABLED` and the provider whose tokens `/mcp` accepts.
fn parse_mcp<F: Fn(&str) -> Option<String>>(
    env: &Lookup<F>,
    auth_mode: AuthMode,
    providers: &[ProviderConfig],
    app_origin: &Url,
    errs: &mut Errors,
) -> Option<McpConfig> {
    if !env.parse("PARCEL_MCP_ENABLED", false, errs) {
        return None;
    }
    if auth_mode != AuthMode::Oidc {
        errs.push("PARCEL_MCP_ENABLED", "the MCP server needs AUTH_MODE=oidc");
        return None;
    }
    // The resource URL is the token audience, which the provider registers
    // as an exact canonical string: https and no port. The value isn't
    // repeated: this may be one that `parse_origin` refused, whatever it is.
    if app_origin.scheme() != "https" || app_origin.port().is_some() {
        errs.push(
            "PARCEL_MCP_ENABLED",
            "the MCP server needs an https PARCEL_APP_ORIGIN without a port",
        );
        return None;
    }
    let id = env.or("PARCEL_MCP_PROVIDER", "slauth").to_ascii_lowercase();
    let Some(provider) = providers.iter().find(|p| p.id == id) else {
        errs.push(
            "PARCEL_MCP_PROVIDER",
            format!("{id:?} is not one of the configured AUTH_PROVIDERS"),
        );
        return None;
    };
    if let Err(e) = stridelabs_mcp::ProtectedResource::new(
        &mcp_resource(app_origin),
        provider.issuer.as_str(),
        ["parcel:read"],
    ) {
        // A fixed phrase: the error that quotes the address is for one that
        // isn't written as `Url` writes it, and this one is.
        errs.push(
            "PARCEL_APP_ORIGIN",
            format!("not usable as an MCP resource: {e}"),
        );
        return None;
    }
    let jwks_url = env.get("PARCEL_MCP_JWKS_URL").unwrap_or_else(|| {
        format!(
            "{}/.well-known/jwks.json",
            provider.issuer.trim_end_matches('/')
        )
    });
    // The keys decide which tokens are genuine; fetch them as securely as
    // the issuer itself is reached.
    if provider.issuer.starts_with("https://") && !jwks_url.starts_with("https://") {
        errs.push(
            "PARCEL_MCP_JWKS_URL",
            "must be an https URL, like the issuer",
        );
        return None;
    }
    Some(McpConfig {
        provider: provider.id.clone(),
        issuer: provider.issuer.clone(),
        jwks_url,
    })
}

fn provider_var(id: &str, suffix: &str) -> String {
    format!("AUTH_{}_{suffix}", id.to_ascii_uppercase())
}

fn callback_url(app_origin: &Url, provider: &str, first: bool) -> String {
    let origin = origin_string(app_origin);
    if first {
        format!("{origin}/auth/callback")
    } else {
        format!("{origin}/auth/callback/{provider}")
    }
}

/// Whether a provider may be at `issuer`: over https, or in development over
/// plain http on this machine. The shared client refuses http to any other
/// host too; said here, it is reported with every other bad setting.
fn issuer_allowed(issuer: &str, app_env: AppEnv) -> bool {
    let Ok(url) = Url::parse(issuer) else {
        return false;
    };
    let this_machine = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" => true,
        "http" => app_env == AppEnv::Development && this_machine,
        _ => false,
    }
}

/// `AUTH_PROVIDERS` and each provider's `AUTH_<ID>_*`. Unset means one
/// provider, `slauth`, configured from the older `SLAUTH_*` variables.
fn parse_providers<F: Fn(&str) -> Option<String>>(
    env: &Lookup<F>,
    app_env: AppEnv,
    auth_mode: AuthMode,
    app_origin: &Url,
    errs: &mut Errors,
) -> Vec<ProviderConfig> {
    let ids: Vec<String> = match env.get("AUTH_PROVIDERS") {
        Some(list) => list
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        None => vec!["slauth".into()],
    };
    let mut providers: Vec<ProviderConfig> = Vec::new();
    for id in ids {
        let valid_id = id.len() <= 32
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        if !valid_id || id == "dev" {
            errs.push(
                "AUTH_PROVIDERS",
                format!("{id:?} is not a provider id: use [a-z][a-z0-9]{{0,31}}, not \"dev\""),
            );
            continue;
        }
        if providers.iter().any(|p| p.id == id) {
            errs.push("AUTH_PROVIDERS", format!("{id:?} is listed twice"));
            continue;
        }
        let var = |suffix: &str| provider_var(&id, suffix);
        let legacy = id == "slauth";
        let cli = parse_cli(env, &id, auth_mode, app_origin, errs);
        let get = |suffix: &str, legacy_key: &str| {
            env.get(&var(suffix))
                .or_else(|| legacy.then(|| env.get(legacy_key)).flatten())
        };
        let issuer = get("ISSUER", "SLAUTH_ISSUER")
            .or_else(|| legacy.then(|| "https://auth.local.stridelabs.ai".to_string()));
        let client_id =
            get("CLIENT_ID", "SLAUTH_CLIENT_ID").or_else(|| legacy.then(|| "parcel".to_string()));
        let (Some(issuer), Some(client_id)) = (issuer, client_id) else {
            if auth_mode == AuthMode::Oidc {
                errs.push(
                    var("ISSUER"),
                    format!("{} and {} are required", var("ISSUER"), var("CLIENT_ID")),
                );
            }
            continue;
        };
        let issuer = issuer.trim().to_string();
        // Whether every check so far passed: the shared client's own come
        // last, and only then, so nothing is reported twice.
        let mut usable = issuer_allowed(&issuer, app_env);
        if !usable {
            errs.push(
                var("ISSUER"),
                "must be an https URL (http is allowed only in development, and only at \
                 localhost or a loopback address)",
            );
        }
        let mut allowed_domains = Vec::new();
        for domain in env
            .get(&var("ALLOWED_DOMAINS"))
            .unwrap_or_default()
            .split(',')
        {
            let domain = domain.trim().trim_start_matches('@').to_ascii_lowercase();
            if domain.is_empty() {
                continue;
            }
            if !domain.contains('.')
                || domain
                    .chars()
                    .any(|c| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
            {
                errs.push(
                    var("ALLOWED_DOMAINS"),
                    format!("{domain:?} is not a domain"),
                );
            }
            allowed_domains.push(domain);
        }
        let trust_email = env.parse(&var("TRUST_EMAIL"), legacy, errs);
        let provider_logout = env.parse(&var("PROVIDER_LOGOUT"), legacy, errs);
        let resource = env
            .get(&var("RESOURCE"))
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        if let Some(r) = &resource {
            // RFC 8707 §2: an absolute URI without a fragment. https, as the
            // issuer, except in development. It is sent exactly as written,
            // so it must also be written as the URL parser would: a value
            // the parser repairs (`https:/host/api`, an upper-case host)
            // would pass here and reach the provider unrepaired.
            match Url::parse(r) {
                Ok(url)
                    if url.as_str() == r
                        && url.fragment().is_none()
                        && (url.scheme() == "https"
                            || (url.scheme() == "http" && app_env == AppEnv::Development)) =>
                {
                    // The command line is told this value, and signs in for
                    // nothing but the server it talks to.
                    if cli.is_some() && url.origin() != app_origin.origin() {
                        errs.push(
                            var("RESOURCE"),
                            "must be at PARCEL_APP_ORIGIN's address with command-line sign-in \
                             on: the command line would refuse to sign in for another",
                        );
                    }
                }
                _ => {
                    usable = false;
                    errs.push(
                        var("RESOURCE"),
                        "must be an https URL in canonical form, without a fragment \
                         (http is allowed only in development)",
                    );
                }
            }
        }
        let client_id = client_id.trim().to_string();
        let client_secret = env
            .get(&var("CLIENT_SECRET"))
            .map(|s| Secret(s.trim().to_string()));
        let client_key = env.get(&var("CLIENT_KEY")).and_then(|pem| {
            if client_secret.is_some() {
                errs.push(
                    var("CLIENT_KEY"),
                    format!("set this or {}, not both", var("CLIENT_SECRET")),
                );
            }
            // The library's errors are fixed text: they never quote the key.
            match AssertionSigner::from_pkcs8_pem(&client_id, &issuer, &pem) {
                Ok(signer) => {
                    if app_env != AppEnv::Development
                        && signer.thumbprint() == LOCAL_CLIENT_KEY_THUMBPRINT
                    {
                        errs.push(
                            var("CLIENT_KEY"),
                            "is the committed local key (dev/slauth), which anyone can sign \
                             with: allowed only in development",
                        );
                    }
                    Some(signer)
                }
                Err(e) => {
                    errs.push(var("CLIENT_KEY"), e.to_string());
                    None
                }
            }
        });
        let provider = ProviderConfig {
            label: env.get(&var("LABEL")).unwrap_or_else(|| id.clone()),
            issuer,
            client_id,
            client_secret,
            client_key,
            allowed_domains,
            trust_email,
            scopes: env
                .get(&var("SCOPES"))
                .unwrap_or_else(|| DEFAULT_SCOPES.to_string()),
            provider_logout,
            resource,
            cli,
            id,
        };
        if usable {
            let callback = callback_url(app_origin, &provider.id, providers.is_empty());
            if let Err((setting, e)) = provider.web_client(callback.clone()) {
                errs.push(provider.env_var(setting), e.to_string());
            }
            // The command line's own client has the same rules; learning them
            // here beats a `parcel login` that can't begin.
            if let Some(cli) = &provider.cli {
                match WebClient::new(&provider.issuer, &cli.client_id, callback, &cli.scopes) {
                    Err(e @ ConfigError::ClientId) => {
                        errs.push(provider.env_var("CLI_CLIENT_ID"), e.to_string());
                    }
                    Err(e @ ConfigError::Scope) => {
                        errs.push(provider.env_var("CLI_SCOPES"), e.to_string());
                    }
                    // Anything else is the issuer's, reported above.
                    _ => {}
                }
            }
        }
        providers.push(provider);
    }
    check_cli_clients(&providers, errs);
    if auth_mode == AuthMode::Oidc && providers.is_empty() {
        errs.push(
            "AUTH_PROVIDERS",
            "AUTH_MODE=oidc needs at least one provider",
        );
    }
    providers
}

/// A provider's `AUTH_<ID>_CLI_*`. `CLI_CLIENT_ID` turns it on; unsetting it
/// and `CLI_AUDIENCE` turns it off, whatever the two others say.
fn parse_cli<F: Fn(&str) -> Option<String>>(
    env: &Lookup<F>,
    id: &str,
    auth_mode: AuthMode,
    app_origin: &Url,
    errs: &mut Errors,
) -> Option<CliConfig> {
    let var = |suffix: &str| provider_var(id, suffix);
    if auth_mode == AuthMode::Dev {
        for suffix in [
            "CLI_CLIENT_ID",
            "CLI_AUDIENCE",
            "CLI_SCOPES",
            "CLI_REVOKES_ONE",
        ] {
            if env.get(&var(suffix)).is_some() {
                errs.push(
                    var(suffix),
                    "command-line sign-in needs AUTH_MODE=oidc: with AUTH_MODE=dev every \
                     request is the same fixed user",
                );
            }
        }
        return None;
    }
    let get = |suffix: &str| env.get(&var(suffix)).map(|v| v.trim().to_string());
    let (client_id, audience) = match (get("CLI_CLIENT_ID"), get("CLI_AUDIENCE")) {
        (Some(client_id), Some(audience)) => (client_id, audience),
        (None, None) => return None,
        (client_id, _) => {
            let (missing, set) = match client_id {
                Some(_) => ("CLI_AUDIENCE", "CLI_CLIENT_ID"),
                None => ("CLI_CLIENT_ID", "CLI_AUDIENCE"),
            };
            errs.push(var(missing), format!("is required with {}", var(set)));
            return None;
        }
    };
    // Each of the two refuses the other's tokens by their audience.
    if audience == mcp_resource(app_origin) {
        errs.push(
            var("CLI_AUDIENCE"),
            "must not be the MCP server's address: its tokens are not the API's",
        );
    }
    let scopes = get("CLI_SCOPES").unwrap_or_else(|| DEFAULT_CLI_SCOPES.to_string());
    if !scopes.split_whitespace().any(|s| s == SCOPE_READ) {
        errs.push(
            var("CLI_SCOPES"),
            format!("must include {SCOPE_READ}: `parcel login` checks the account with it"),
        );
    }
    Some(CliConfig {
        client_id,
        audience,
        scopes,
        revokes_one: env.parse(&var("CLI_REVOKES_ONE"), id == "slauth", errs),
    })
}

/// What only shows with every provider read: a token names its issuer and its
/// client, and those two must say which provider's command line it is.
fn check_cli_clients(providers: &[ProviderConfig], errs: &mut Errors) {
    for (i, provider) in providers.iter().enumerate() {
        let Some(cli) = &provider.cli else { continue };
        let setting = provider.env_var("CLI_CLIENT_ID");
        let at_issuer = |p: &&ProviderConfig| p.issuer == provider.issuer;
        if let Some(web) = providers
            .iter()
            .filter(at_issuer)
            .find(|p| p.client_id == cli.client_id)
        {
            errs.push(
                setting.clone(),
                format!(
                    "must be a client of its own, not the web app's ({})",
                    web.env_var("CLIENT_ID")
                ),
            );
        }
        if let Some(other) = providers[..i]
            .iter()
            .filter(at_issuer)
            .find(|p| p.cli.is_some())
        {
            errs.push(
                setting,
                format!(
                    "{} is set for the same issuer: a token couldn't say which of the two \
                     providers it is from",
                    other.env_var("CLI_CLIENT_ID")
                ),
            );
        }
    }
}

/// The MCP server's address, which is the audience its tokens must carry.
fn mcp_resource(app_origin: &Url) -> String {
    format!("{}/mcp", origin_string(app_origin))
}

/// `scheme://host[:port]` without a trailing slash.
pub fn origin_string(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// `PARCEL_APP_ORIGIN` and `PARCEL_CONTENT_ORIGIN`. Both are written into
/// policies and into the page helper, so each is an exact origin or an error.
/// Plain http is as good here, in production too.
fn parse_origin<F: Fn(&str) -> Option<String>>(
    env: &Lookup<F>,
    key: &str,
    default: &Url,
    errs: &mut Errors,
) -> Url {
    let Some(raw) = env.get(key) else {
        return default.clone();
    };
    let raw = raw.trim();
    written_origin(raw).unwrap_or_else(|why| {
        errs.push(key, why);
        // What `Url` makes of it, where that is a place at all, so that the
        // settings compared with this one don't add complaints of their own.
        Url::parse(raw)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .unwrap_or_else(|| default.clone())
    })
}

/// `PARCEL_EMBED_ORIGINS`: the origins of other apps, separated by commas.
///
/// They are written into a policy and compared with what browsers send, so an
/// entry is an exact origin or an error. Only these name nobody, and without a
/// complaint: a value of blanks alone, which is unset as for every variable
/// ([`Lookup::get`]), and one of commas alone, as empty entries are passed over.
fn parse_embed_origins<F: Fn(&str) -> Option<String>>(
    env: &Lookup<F>,
    app_env: AppEnv,
    app_origin: &Url,
    content_origin: &Url,
    errs: &mut Errors,
) -> Vec<String> {
    const KEY: &str = "PARCEL_EMBED_ORIGINS";
    let mut origins: Vec<String> = Vec::new();
    let list = env.get(KEY).unwrap_or_default();
    // Spaces around an entry are how one writes a list. Any other blank beside
    // an entry (a tab, a line end, U+00A0) is a slip that `Url` would hide.
    let entries = list
        .split(',')
        .map(|e| e.trim_matches(' '))
        .filter(|e| !e.is_empty());
    for (i, entry) in entries.enumerate() {
        let origin = exact_origin(entry, app_env).and_then(|origin| {
            if origin == origin_string(app_origin) {
                Err("is Parcel's own app, which always may")
            } else if origin == origin_string(content_origin) {
                Err("is Parcel's content origin, where other people's pages run")
            } else {
                Ok(origin)
            }
        });
        match origin {
            Ok(origin) if origins.contains(&origin) => {}
            Ok(origin) => origins.push(origin),
            // By its place: an entry may hold a password.
            Err(why) => errs.push(KEY, format!("entry {} {why}", i + 1)),
        }
    }
    origins
}

/// The http(s) origin that `value` is, if it is one and nothing more.
///
/// `Url` mends what it reads: it drops tabs and line ends, resolves `..`,
/// turns `\` into `/`, a Unicode name into ASCII and `127.1` into `127.0.0.1`.
/// So the origin it finds has to be the value as it was written, but for
/// capitals, the scheme's own port and one slash at the end. The complaints
/// don't repeat the value: it may hold a password.
fn written_origin(value: &str) -> Result<Url, &'static str> {
    const SHAPE: &str = "must be an origin (scheme://host[:port]), in ASCII, and nothing else";
    let url = Url::parse(value).map_err(|_| SHAPE)?;
    let origin = origin_string(&url);
    let written = value.strip_suffix('/').unwrap_or(value);
    let written = written.to_ascii_lowercase();
    // `port` is `None` for the scheme's own, which `origin` leaves out.
    let with_port = match url.port() {
        None => url.port_or_known_default().map(|p| format!("{origin}:{p}")),
        Some(_) => None,
    };
    if written != origin && Some(written) != with_port {
        return Err(SHAPE);
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err("must be an http(s) origin");
    }
    // A policy can't name an IPv6 address, and has its own meaning for `*`,
    // `;`, `,` and quotes, all of which `Url` takes in a host.
    let plain = |host: &str| {
        host.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    };
    if !url.host_str().is_some_and(plain) {
        return Err("must name one host, in letters, digits, `-` and `.` (no wildcard)");
    }
    Ok(url)
}

/// Another app's origin, as a browser writes it: of https, but for this
/// machine's own in development.
fn exact_origin(entry: &str, app_env: AppEnv) -> Result<String, &'static str> {
    let url = written_origin(entry)?;
    let this_machine = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    if url.scheme() == "https" || (app_env == AppEnv::Development && this_machine) {
        Ok(origin_string(&url))
    } else {
        Err("must be https (plain http only in development, at localhost or 127.0.0.1)")
    }
}

fn validate_limits(l: &Limits, errs: &mut Errors) {
    let positive: [(&str, i64); 8] = [
        ("PARCEL_MAX_ENTRY_BYTES", l.max_entry_bytes),
        ("PARCEL_MAX_FILE_BYTES", l.max_file_bytes),
        ("PARCEL_MAX_UPLOAD_BYTES", l.max_upload_bytes),
        (
            "PARCEL_MAX_FILES_PER_UPLOAD",
            i64::from(l.max_files_per_upload),
        ),
        (
            "PARCEL_MAX_FILES_PER_VERSION",
            i64::from(l.max_files_per_version),
        ),
        ("PARCEL_MAX_VERSION_BYTES", l.max_version_bytes),
        ("PARCEL_MAX_DATA_BYTES", l.max_data_bytes),
        ("PARCEL_MAX_DATA_VALUE_BYTES", l.max_data_value_bytes),
    ];
    for (key, value) in positive {
        if value <= 0 {
            errs.push(key, "must be greater than zero");
        }
    }
    if l.user_quota_bytes < 0 {
        errs.push(
            "PARCEL_USER_QUOTA_BYTES",
            "must be zero (unlimited) or positive",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn load(pairs: &[(&str, &str)]) -> Result<Config> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(move |k| map.get(k).cloned())
    }

    #[test]
    fn defaults_load() {
        let c = load(&[]).unwrap();
        assert_eq!(c.app_env, AppEnv::Development);
        assert_eq!(c.auth_mode, AuthMode::Oidc);
        assert_eq!(c.providers.len(), 1);
        assert!(c.allow_public);
        assert_eq!(c.limits.max_file_bytes, 15 * MIB);
        assert_eq!(c.app_origin_str(), "https://parcel.local.stridelabs.ai");
    }

    #[test]
    fn dev_auth_is_refused_in_production() {
        let err = load(&[
            ("APP_ENV", "production"),
            ("AUTH_MODE", "dev"),
            ("PARCEL_CONTENT_SIGNING_KEY", &"k".repeat(40)),
        ])
        .unwrap_err();
        assert!(
            err.to_string().contains("AUTH_MODE=dev is forbidden"),
            "{err}"
        );
    }

    #[test]
    fn production_requires_a_signing_key() {
        let err = load(&[("APP_ENV", "production")]).unwrap_err();
        assert!(
            err.to_string().contains("PARCEL_CONTENT_SIGNING_KEY"),
            "{err}"
        );
        let ok = load(&[
            ("APP_ENV", "production"),
            ("PARCEL_CONTENT_SIGNING_KEY", &"k".repeat(40)),
        ])
        .unwrap();
        assert_eq!(ok.log_format, LogFormat::Json);
    }

    #[test]
    fn log_format_accepts_cloud() {
        for (value, format) in [
            ("text", LogFormat::Text),
            ("json", LogFormat::Json),
            ("cloud", LogFormat::Cloud),
            ("Cloud", LogFormat::Cloud),
        ] {
            let c = load(&[("LOG_FORMAT", value)]).unwrap();
            assert_eq!(c.log_format, format, "{value}");
        }
    }

    #[test]
    fn content_origin_must_differ() {
        let err = load(&[
            ("PARCEL_APP_ORIGIN", "https://a.example"),
            ("PARCEL_CONTENT_ORIGIN", "https://a.example"),
        ])
        .unwrap_err();
        assert!(err.to_string().contains("must differ"), "{err}");
    }

    /// Three rules for blanks: alone they are no value; spaces around entries,
    /// and entries of nothing, are passed over; others beside an entry are not.
    #[test]
    fn blanks_in_embed_origins() {
        const KEY: &str = "PARCEL_EMBED_ORIGINS";
        for nobody in [
            " ",
            "   ",
            "\t",
            "\n",
            "\r\n",
            "\u{a0}",
            " \t\u{a0}\n",
            ",",
            ",,",
            " , ,",
        ] {
            let c = load(&[(KEY, nobody)]).unwrap_or_else(|e| panic!("{nobody:?}: {e}"));
            assert!(c.embed_origins.is_empty(), "{nobody:?}");
        }
        for spaced in [
            " https://a.test",
            "https://a.test  ,",
            ",, https://a.test , ",
        ] {
            let c = load(&[(KEY, spaced)]).unwrap_or_else(|e| panic!("{spaced:?}: {e}"));
            assert_eq!(c.embed_origins, ["https://a.test"], "{spaced:?}");
        }
        for blank in ["\t", "\n", "\r", "\r\n", "\u{a0}"] {
            for value in [
                format!("{blank}https://a.test"),
                format!("https://a.test{blank}"),
                format!("https://a.test,{blank}https://b.test"),
                // An entry of its own, beside a good one.
                format!("https://a.test,{blank}"),
            ] {
                let err = load(&[(KEY, &value)]).expect_err(&value).to_string();
                assert!(err.contains(KEY), "{value:?}: {err}");
            }
        }
    }

    /// None of these is an origin as one is written. The first ones say
    /// something else in a policy; most of the rest `Url` turns into a good
    /// origin, which isn't what the value says.
    const NOT_AN_ORIGIN: &[&str] = &[
        "*",
        "https://*",
        "https://*.stridelabs.ai",
        "https://a.test;sandbox",
        "'none'",
        "https://'none'",
        "a.test",
        "ftp://a.test",
        "null",
        "https://a.test/app",
        "https://a.test?",
        "https://a.test/?q=1",
        "https://a.test/#x",
        "https://ada@a.test",
        "https://ada:pw@a.test",
        "https://a.test@evil.test",
        "https://[::1]",
        "https://a_b.test",
        "https://a.test/folder/..",
        "https://a.test/.",
        "https://a.test/%2e",
        "https://a.test//",
        "https://a.te\tst",
        "https://a.te\nst",
        "https://a.te\rst",
        "\u{1}https://a.test",
        "https://b\u{fc}cher.test",
        "https://\u{ff41}.test",
        "https://a.te\u{ad}st",
        "https://%61.test",
        "https:a.test",
        "https:/a.test",
        "https:///a.test",
        "https:\\\\a.test",
        "https://a.test\\",
        "https://@a.test",
        "https://:@a.test",
        "https://a.test:",
        "https://a.test:0443",
        "https://a.test:08443",
        "https://0x7f.1",
        "https://127.1",
    ];

    /// The app's and the content's: as written, with the two ways to write the
    /// scheme's own port, and http wherever the operator wants it.
    #[test]
    fn parcels_own_origins_are_exact_origins() {
        const APP: &str = "PARCEL_APP_ORIGIN";
        const CONTENT: &str = "PARCEL_CONTENT_ORIGIN";
        let key = "k".repeat(40);
        let load = |name: &str, value: &str, app_env: &str| {
            load(&[
                ("APP_ENV", app_env),
                ("PARCEL_CONTENT_SIGNING_KEY", &key),
                (name, value),
            ])
        };
        for app_env in ["development", "production"] {
            for (value, origin) in [
                ("https://a.test", "https://a.test"),
                ("HTTPS://A.Test:443/", "https://a.test"),
                (" https://a.test:8443\n", "https://a.test:8443"),
                ("http://localhost:8106", "http://localhost:8106"),
                ("http://127.0.0.1:8106", "http://127.0.0.1:8106"),
                ("http://parcel.internal", "http://parcel.internal"),
                ("http://parcel.internal:80", "http://parcel.internal"),
                (
                    "https://xn--bcher-kva.test:443",
                    "https://xn--bcher-kva.test",
                ),
            ] {
                let c = load(APP, value, app_env).unwrap();
                assert_eq!(c.app_origin_str(), origin, "{app_env} {value:?}");
                let c = load(CONTENT, value, app_env).unwrap();
                assert_eq!(c.content_origin_str(), origin, "{app_env} {value:?}");
            }
            for name in [APP, CONTENT] {
                for bad in NOT_AN_ORIGIN
                    .iter()
                    .chain(&["https://a.test,https://b.test"])
                {
                    let err = load(name, bad, app_env).expect_err(bad).to_string();
                    // One complaint, with the setting's name and not its value.
                    let complaints: Vec<_> = err.lines().skip(1).collect();
                    assert_eq!(complaints.len(), 1, "{bad:?}: {err}");
                    assert!(
                        complaints[0].starts_with(&format!("  {name}: must ")),
                        "{bad:?}: {err}"
                    );
                    assert!(!err.contains(bad) && !err.contains("pw"), "{err}");
                }
            }
        }
    }

    /// What was refused is in no complaint, those of the settings that are
    /// compared with it included: something pasted by mistake may be anything.
    #[test]
    fn no_complaint_repeats_a_refused_origin() {
        let canaries = [
            "http://canary_secret.example",
            "http://canary_secret.example:8106",
            "https://canary_secret.example",
            "https://canary_secret.example:8443/x",
            "https://canary;secret.example",
            "https://ada:canary-secret@parcel.example",
            "https://parcel.example/canary-secret",
            "https://parcel.example:8443/?key=canary-secret",
            "canary-secret://parcel.example",
            "canary-secret",
        ];
        let everything_on = [
            ("PARCEL_MCP_ENABLED", "true"),
            ("AUTH_SLAUTH_CLI_CLIENT_ID", "parcel-cli"),
            ("AUTH_SLAUTH_CLI_AUDIENCE", "parcel"),
            ("AUTH_SLAUTH_RESOURCE", "https://elsewhere.example/api"),
            ("PARCEL_EMBED_ORIGINS", "https://other.example"),
        ];
        for name in ["PARCEL_APP_ORIGIN", "PARCEL_CONTENT_ORIGIN"] {
            for bad in canaries.iter().chain(NOT_AN_ORIGIN) {
                let mut vars = everything_on.to_vec();
                vars.push((name, bad));
                let err = load(&vars).expect_err(bad).to_string();
                assert!(err.contains(&format!("{name}: must ")), "{bad:?}: {err}");
                assert!(!err.contains("canary"), "{bad:?}: {err}");
                assert!(!err.contains(bad), "{bad:?}: {err}");
                // Nor what `Url` makes of it.
                if let Some(host) = Url::parse(bad).ok().as_ref().and_then(Url::host_str) {
                    assert!(!err.contains(host), "{bad:?}: {err}");
                }
            }
        }
    }

    /// The operator is told of the slip, and not of what would follow from it:
    /// the resource is at the address that was meant.
    #[test]
    fn a_bad_origin_is_the_only_complaint() {
        let mut vars = vec![
            ("AUTH_SLAUTH_CLI_CLIENT_ID", "parcel-cli"),
            ("AUTH_SLAUTH_CLI_AUDIENCE", "parcel"),
            ("AUTH_SLAUTH_RESOURCE", "https://a.test/api"),
            ("PARCEL_APP_ORIGIN", "https://a.test"),
        ];
        load(&vars).unwrap();
        vars[3].1 = "https://a.test:0443";
        let err = load(&vars).unwrap_err().to_string();
        assert_eq!(err.lines().count(), 2, "{err}");
        assert!(
            err.contains("PARCEL_APP_ORIGIN: must be an origin"),
            "{err}"
        );
    }

    #[test]
    fn embed_origins_are_exact_origins() {
        assert!(load(&[]).unwrap().embed_origins.is_empty());
        for (value, origins) in [
            ("", &[][..]),
            (" , ", &[]),
            ("https://a.test", &["https://a.test"]),
            (
                " https://A.Test:443/ ,https://b.test:8443, https://a.test",
                &["https://a.test", "https://b.test:8443"],
            ),
            (
                "http://localhost:5181,http://127.0.0.1:9",
                &["http://localhost:5181", "http://127.0.0.1:9"],
            ),
            ("HTTPS://A.TEST:443", &["https://a.test"]),
            ("http://localhost:80/", &["http://localhost"]),
            // A Unicode name, as browsers send it.
            (
                "https://xn--bcher-kva.test",
                &["https://xn--bcher-kva.test"],
            ),
        ] {
            let c = load(&[("PARCEL_EMBED_ORIGINS", value)]).unwrap();
            assert_eq!(c.embed_origins, origins, "{value:?}");
            let expected = [&["https://parcel.local.stridelabs.ai"], origins].concat();
            assert_eq!(c.frame_ancestors(), expected.join(" "));
        }
        let only_here = [
            "http://a.test",
            "http://localhost.evil.test",
            "https://parcel.local.stridelabs.ai",
            "https://parcelcontent.local.stridelabs.ai:443",
            "https://a.test\n",
            "\thttps://a.test",
            "https://a.test\u{a0}",
        ];
        for bad in NOT_AN_ORIGIN.iter().chain(&only_here) {
            // The good entry before it doesn't carry the bad one through.
            let err = load(&[("PARCEL_EMBED_ORIGINS", &format!("https://ok.test,{bad}"))])
                .expect_err(bad)
                .to_string();
            assert!(
                err.contains("PARCEL_EMBED_ORIGINS: entry 2 "),
                "{bad}: {err}"
            );
            assert!(!err.contains("pw"), "{err}");
        }
        for (value, ok) in [("http://localhost:5181", false), ("https://a.test", true)] {
            let c = load(&[
                ("APP_ENV", "production"),
                ("PARCEL_CONTENT_SIGNING_KEY", &"k".repeat(40)),
                ("PARCEL_EMBED_ORIGINS", value),
            ]);
            assert_eq!(c.is_ok(), ok, "{value}");
        }
    }

    /// `GOOGLE_CREDENTIALS` is a key: a `Debug` of the config (a startup
    /// log, a panic message) shows that one is set, never the value.
    #[test]
    fn google_credentials_never_print() {
        let c = load(&[
            ("BLOB_BACKEND", "gcs"),
            ("GCS_BUCKET", "parcel-blobs"),
            ("GOOGLE_CREDENTIALS", "Q0FOQVJZLWtleS1tYXRlcmlhbA=="),
        ])
        .unwrap();
        let BlobBackend::Gcs {
            credentials_b64, ..
        } = &c.blob_backend
        else {
            panic!("gcs backend")
        };
        assert_eq!(
            credentials_b64.as_ref().map(|s| s.0.as_str()),
            Some("Q0FOQVJZLWtleS1tYXRlcmlhbA==")
        );
        let debug = format!("{c:?}");
        assert!(!debug.contains("Q0FOQVJZ"), "{debug}");
        assert!(debug.contains("Secret(<redacted>)"), "{debug}");
    }

    #[test]
    fn port_env_is_honored() {
        let c = load(&[("PORT", "9000")]).unwrap();
        assert_eq!(c.bind_addr.port(), 9000);
        let c = load(&[("PORT", "9000"), ("BIND_ADDR", "127.0.0.1:7000")]).unwrap();
        assert_eq!(c.bind_addr.port(), 7000);
    }

    #[test]
    fn reports_every_bad_value() {
        let err = load(&[
            ("PARCEL_MAX_FILE_BYTES", "lots"),
            ("BLOB_BACKEND", "gcs"),
            ("LOG_FORMAT", "xml"),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("PARCEL_MAX_FILE_BYTES"), "{err}");
        assert!(err.contains("GCS_BUCKET"), "{err}");
        assert!(err.contains("LOG_FORMAT"), "{err}");
    }

    #[test]
    fn empty_values_count_as_unset() {
        let c = load(&[("APP_ENV", ""), ("BLOB_BACKEND", " ")]).unwrap();
        assert_eq!(c.app_env, AppEnv::Development);
        assert!(matches!(c.blob_backend, BlobBackend::Fs { .. }));
    }

    #[test]
    fn legacy_slauth_vars_configure_one_provider() {
        let c = load(&[
            ("AUTH_MODE", "slauth"),
            ("SLAUTH_ISSUER", "https://auth.example"),
            ("SLAUTH_CLIENT_ID", "parcel-x"),
        ])
        .unwrap();
        assert_eq!(c.auth_mode, AuthMode::Oidc);
        let [p] = c.providers.as_slice() else {
            panic!("one provider")
        };
        assert_eq!(
            (p.id.as_str(), p.issuer.as_str(), p.client_id.as_str()),
            ("slauth", "https://auth.example", "parcel-x")
        );
        assert!(p.trust_email, "slauth sends no email_verified");
        assert!(p.client_secret.is_none());
    }

    #[test]
    fn resource_is_off_unless_set() {
        let c = load(&[]).unwrap();
        assert_eq!(c.providers[0].resource, None);
        let c = load(&[("AUTH_SLAUTH_RESOURCE", " ")]).unwrap();
        assert_eq!(c.providers[0].resource, None, "empty counts as unset");
        let c = load(&[(
            "AUTH_SLAUTH_RESOURCE",
            " https://parcel.local.stridelabs.ai/api ",
        )])
        .unwrap();
        assert_eq!(
            c.providers[0].resource.as_deref(),
            Some("https://parcel.local.stridelabs.ai/api")
        );
        // Per provider: one with a resource, one without.
        let c = load(&[
            ("AUTH_PROVIDERS", "slauth,okta"),
            ("AUTH_SLAUTH_RESOURCE", "https://parcel.example/api"),
            ("AUTH_OKTA_ISSUER", "https://acme.okta.com"),
            ("AUTH_OKTA_CLIENT_ID", "0oa1"),
        ])
        .unwrap();
        assert_eq!(
            c.provider("slauth").unwrap().resource.as_deref(),
            Some("https://parcel.example/api")
        );
        assert_eq!(c.provider("okta").unwrap().resource, None);
    }

    #[test]
    fn bad_resources_are_reported() {
        for bad in [
            "parcel",
            "/api",
            "ftp://parcel.example/api",
            "https://p.example/api#x",
            // Repaired by the parser, then sent as written.
            "https:/parcel.example/api",
            "https://Parcel.example/api",
            "https://parcel.example:443/api",
            "https://parcel.example/a/../api",
        ] {
            let err = load(&[("AUTH_SLAUTH_RESOURCE", bad)])
                .unwrap_err()
                .to_string();
            assert!(err.contains("AUTH_SLAUTH_RESOURCE"), "{bad}: {err}");
        }
        // http only in development, as for the issuer.
        assert!(load(&[("AUTH_SLAUTH_RESOURCE", "http://127.0.0.1:9/api")]).is_ok());
        let err = load(&[
            ("APP_ENV", "production"),
            ("AUTH_SLAUTH_RESOURCE", "http://parcel.example/api"),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("AUTH_SLAUTH_RESOURCE"), "{err}");
    }

    const LOCAL_KEY: &str = include_str!("../../../dev/slauth/parcel-client-key.pem");
    /// `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256`,
    /// made for this test: any key but the committed local one.
    const OTHER_KEY: &str = "\
-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgptFderynI8tVv4vS\n\
1J8/TJsHKCKoWDxL1/AUfMJMkGWhRANCAASZc9CDFExdf8noS7M0WDQfRXq3e2rR\n\
NsudtpACJsGQkwrNEb6vZKa+aGtS0iDhU6Do9jv8fLjlmnpUBDUJa3kI\n\
-----END PRIVATE KEY-----\n";

    fn production(pairs: &[(&str, &str)]) -> Result<Config> {
        let signing_key = "k".repeat(40);
        let mut all = vec![
            ("APP_ENV", "production"),
            ("PARCEL_CONTENT_SIGNING_KEY", signing_key.as_str()),
        ];
        all.extend_from_slice(pairs);
        load(&all)
    }

    #[test]
    fn a_client_key_is_off_unless_set() {
        assert!(load(&[]).unwrap().providers[0].client_key.is_none());
        let c = production(&[("AUTH_SLAUTH_CLIENT_KEY", " \n")]).unwrap();
        assert!(c.providers[0].client_key.is_none(), "empty counts as unset");
    }

    #[test]
    fn a_client_key_signs_for_its_provider() {
        let c = load(&[
            ("SLAUTH_ISSUER", " https://auth.example "),
            ("SLAUTH_CLIENT_ID", " parcel-x "),
            ("AUTH_SLAUTH_CLIENT_KEY", LOCAL_KEY),
        ])
        .unwrap();
        let signer = c.providers[0].client_key.as_ref().expect("a signer");
        assert_eq!(signer.client_id(), "parcel-x");
        assert_eq!(signer.issuer(), "https://auth.example");
        assert_eq!(signer.thumbprint(), LOCAL_CLIENT_KEY_THUMBPRINT);
        let body = LOCAL_KEY.lines().nth(1).unwrap();
        assert!(
            !format!("{c:?}").contains(body),
            "the key stays out of Debug"
        );
        // A deployed key, in production.
        let c = production(&[("AUTH_SLAUTH_CLIENT_KEY", OTHER_KEY)]).unwrap();
        assert!(c.providers[0].client_key.is_some());
    }

    #[test]
    fn unusable_client_keys_are_refused_by_name() {
        let body = OTHER_KEY.lines().nth(1).unwrap();
        let public = OTHER_KEY.replace("PRIVATE KEY", "PUBLIC KEY");
        let cut = OTHER_KEY.replace("-----END PRIVATE KEY-----", "");
        let damaged = OTHER_KEY.replacen(&body[..8], "AAAAAAAA", 1);
        for bad in ["not a key", body, &public, &cut, &damaged] {
            let err = production(&[("AUTH_SLAUTH_CLIENT_KEY", bad)])
                .unwrap_err()
                .to_string();
            assert!(err.contains("AUTH_SLAUTH_CLIENT_KEY"), "{err}");
            assert!(!err.contains(&body[8..24]), "quotes the key: {err}");
        }
        let err = production(&[("AUTH_SLAUTH_CLIENT_KEY", LOCAL_KEY)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("AUTH_SLAUTH_CLIENT_KEY"), "{err}");
        assert!(err.contains("committed local key"), "{err}");
        let err = production(&[
            ("AUTH_SLAUTH_CLIENT_KEY", OTHER_KEY),
            ("AUTH_SLAUTH_CLIENT_SECRET", "s3cret"),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("AUTH_SLAUTH_CLIENT_SECRET, not both"), "{err}");
    }

    #[test]
    fn several_providers_load_in_order() {
        let c = load(&[
            ("AUTH_PROVIDERS", "okta, keycloak"),
            ("AUTH_OKTA_ISSUER", "https://acme.okta.com"),
            ("AUTH_OKTA_CLIENT_ID", "0oa1"),
            ("AUTH_OKTA_CLIENT_SECRET", "s3cret"),
            ("AUTH_OKTA_LABEL", "Acme (US)"),
            ("AUTH_OKTA_ALLOWED_DOMAINS", "Acme.com, @us.acme.com"),
            ("AUTH_KEYCLOAK_ISSUER", "https://kc.acme.eu/realms/acme"),
            ("AUTH_KEYCLOAK_CLIENT_ID", "parcel"),
            ("PARCEL_ALLOW_PUBLIC", "false"),
            ("PARCEL_TOKEN_LOGIN_MAX_AGE_DAYS", "0"),
        ])
        .unwrap();
        let ids: Vec<&str> = c.providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["okta", "keycloak"]);
        let okta = c.provider("okta").unwrap();
        assert_eq!(okta.label, "Acme (US)");
        assert_eq!(okta.allowed_domains, ["acme.com", "us.acme.com"]);
        assert!(!okta.trust_email);
        assert!(okta.allows_domain("us.acme.com") && !okta.allows_domain("gmail.com"));
        assert!(
            !format!("{okta:?}").contains("s3cret"),
            "secrets stay out of Debug"
        );
        assert_eq!(c.provider("keycloak").unwrap().label, "keycloak");
        // The first keeps the plain address, whatever it is called.
        let app = c.app_origin_str();
        assert_eq!(c.auth_callback_url("okta"), format!("{app}/auth/callback"));
        assert_eq!(
            c.auth_callback_url("keycloak"),
            format!("{app}/auth/callback/keycloak")
        );
        assert!(
            c.domain_can_sign_in("anything.eu"),
            "keycloak takes any domain"
        );
        assert!(!c.allow_public);
        assert_eq!(c.token_login_max_age, None);
    }

    #[test]
    fn bad_providers_are_reported() {
        let err = load(&[
            ("AUTH_PROVIDERS", "okta,Bad-Id,okta,dev"),
            ("AUTH_OKTA_ISSUER", "ftp://acme"),
            ("AUTH_OKTA_CLIENT_ID", "x"),
            ("AUTH_OKTA_ALLOWED_DOMAINS", "nodot"),
        ])
        .unwrap_err()
        .to_string();
        for needle in [
            "\"bad-id\" is not a provider id",
            "\"okta\" is listed twice",
            "\"dev\" is not a provider id",
            "AUTH_OKTA_ISSUER",
            "\"nodot\" is not a domain",
        ] {
            assert!(err.contains(needle), "{needle} missing from: {err}");
        }
        let err = load(&[("AUTH_PROVIDERS", "okta")]).unwrap_err().to_string();
        assert!(err.contains("AUTH_OKTA_CLIENT_ID are required"), "{err}");
        let err = load(&[
            ("APP_ENV", "production"),
            ("PARCEL_CONTENT_SIGNING_KEY", &"k".repeat(40)),
            ("AUTH_PROVIDERS", "kc"),
            ("AUTH_KC_ISSUER", "http://kc.internal/realms/a"),
            ("AUTH_KC_CLIENT_ID", "parcel"),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("must be an https URL"), "{err}");
    }

    /// Any other http host would be refused by the shared client later, apart
    /// from the other errors.
    #[test]
    fn plain_http_issuers_are_on_this_machine_and_in_development() {
        let issuer = |env: &str, issuer: &str| {
            load(&[
                ("APP_ENV", env),
                ("PARCEL_CONTENT_SIGNING_KEY", &"k".repeat(40)),
                ("AUTH_PROVIDERS", "kc"),
                ("AUTH_KC_ISSUER", issuer),
                ("AUTH_KC_CLIENT_ID", "parcel"),
            ])
        };
        let here = ["http://localhost:1", "http://127.0.0.1:1", "http://[::1]:1"];
        for ok in here {
            let c = issuer("development", ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
            assert_eq!(c.providers[0].issuer, ok);
        }
        let elsewhere = ["http://x.localhost", "http://keycloak:8080"];
        let refused = elsewhere
            .map(|i| ("development", i))
            .into_iter()
            .chain(here.map(|i| ("production", i)));
        for (env, bad) in refused {
            let err = issuer(env, bad).unwrap_err().to_string();
            let why = "AUTH_KC_ISSUER: must be an https URL (http is allowed only in \
                       development, and only at localhost or a loopback address)";
            assert!(err.contains(why), "{env}, {bad}: {err}");
            assert_eq!(err.matches("AUTH_KC_ISSUER").count(), 1, "once: {err}");
        }
    }

    /// What the shared client would refuse stops the start here, by name and
    /// beside the other errors.
    #[test]
    fn settings_no_sign_in_could_use_are_refused_by_name() {
        for (setting, value) in [
            ("AUTH_SLAUTH_ISSUER", "https://auth.example/?realm=a"),
            ("AUTH_SLAUTH_CLIENT_ID", "par cel"),
            ("AUTH_SLAUTH_SCOPES", "email profile"),
        ] {
            let err = load(&[(setting, value), ("LOG_FORMAT", "xml")])
                .unwrap_err()
                .to_string();
            assert!(err.contains(&format!("{setting}: ")), "{setting}: {err}");
            assert!(err.contains("LOG_FORMAT: "), "{err}");
        }
    }

    const CLI_ON: [(&str, &str); 2] = [
        ("AUTH_SLAUTH_CLI_CLIENT_ID", "parcel-cli"),
        (
            "AUTH_SLAUTH_CLI_AUDIENCE",
            "https://parcel.local.stridelabs.ai/api",
        ),
    ];

    /// The local slauth, and a second provider `kc`.
    fn with_keycloak<'a>(more: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut pairs = vec![
            ("AUTH_PROVIDERS", "slauth,kc"),
            ("AUTH_KC_ISSUER", "https://kc.example/realms/parcel"),
            ("AUTH_KC_CLIENT_ID", "parcel"),
        ];
        pairs.extend(more);
        pairs
    }

    #[test]
    fn command_line_sign_in_is_off_unless_set_and_has_defaults() {
        assert_eq!(load(&[]).unwrap().providers[0].cli, None);
        // Turning it off again takes unsetting these two alone.
        let left = [
            ("AUTH_SLAUTH_CLI_SCOPES", "openid parcel:read"),
            ("AUTH_SLAUTH_CLI_REVOKES_ONE", "false"),
        ];
        assert_eq!(load(&left).unwrap().providers[0].cli, None);

        let c = load(&CLI_ON).unwrap();
        assert_eq!(
            c.providers[0].cli,
            Some(CliConfig {
                client_id: "parcel-cli".into(),
                audience: "https://parcel.local.stridelabs.ai/api".into(),
                scopes: "openid offline_access email profile parcel:read parcel:write".into(),
                revokes_one: true,
            })
        );

        let c = load(&with_keycloak(&[
            ("AUTH_KC_CLI_CLIENT_ID", "parcel-cli"),
            ("AUTH_KC_CLI_AUDIENCE", "parcel-api"),
            ("AUTH_KC_CLI_SCOPES", "openid parcel:read"),
        ]))
        .unwrap();
        assert_eq!(c.providers[0].cli, None, "per provider");
        let kc = c.providers[1].cli.as_ref().unwrap();
        assert_eq!(kc.scopes, "openid parcel:read");
        assert!(!kc.revokes_one, "only slauth is known to end one alone");

        let c = load(&with_keycloak(&[
            ("AUTH_KC_CLI_CLIENT_ID", "parcel-cli"),
            ("AUTH_KC_CLI_AUDIENCE", "parcel-api"),
            ("AUTH_KC_CLI_REVOKES_ONE", "true"),
        ]))
        .unwrap();
        assert!(c.providers[1].cli.as_ref().unwrap().revokes_one);
    }

    /// Each case is a working setup with one thing changed, and the error
    /// names the setting to change back.
    #[test]
    fn command_line_settings_that_let_the_wrong_token_in_are_refused() {
        let refused = |pairs: &[(&str, &str)], setting: &str, why: &str| {
            let err = load(pairs).unwrap_err().to_string();
            let line = err.lines().find(|l| l.contains(&format!("{setting}: ")));
            assert!(line.is_some_and(|l| l.contains(why)), "{setting}: {err}");
        };
        let (client, audience) = (CLI_ON[0], CLI_ON[1]);
        let (client_id, api) = ("AUTH_SLAUTH_CLI_CLIENT_ID", "AUTH_SLAUTH_CLI_AUDIENCE");

        refused(&[client], api, "is required with AUTH_SLAUTH_CLI_CLIENT_ID");
        refused(
            &[audience],
            client_id,
            "is required with AUTH_SLAUTH_CLI_AUDIENCE",
        );
        let web = load(&[]).unwrap().providers[0].client_id.clone();
        refused(
            &[(client_id, &web), audience],
            client_id,
            "not the web app's",
        );
        let mcp = "https://parcel.local.stridelabs.ai/mcp";
        refused(
            &[client, (api, mcp)],
            api,
            "must not be the MCP server's address",
        );
        refused(&[(client_id, "par cel"), audience], client_id, "client");
        let no_openid = ("AUTH_SLAUTH_CLI_SCOPES", "parcel:read");
        refused(&[client, audience, no_openid], no_openid.0, "openid");

        // The same issuer twice.
        let same = |web: &'static str, cli: &'static str| {
            let mut pairs = with_keycloak(&[
                client,
                audience,
                ("AUTH_KC_CLI_CLIENT_ID", cli),
                ("AUTH_KC_CLI_AUDIENCE", "parcel-api"),
            ]);
            pairs[1].1 = "https://auth.local.stridelabs.ai";
            pairs[2].1 = web;
            pairs
        };
        let other = "AUTH_KC_CLI_CLIENT_ID";
        refused(
            &same("kc-web", "kc-cli"),
            other,
            "is set for the same issuer",
        );
        // Another provider's web client is no more the command line's than
        // this provider's own.
        let mut pairs = same("kc-web", "kc-cli");
        pairs.truncate(5);
        load(&pairs).unwrap();
        pairs[2].1 = client.1;
        refused(&pairs, client_id, "AUTH_KC_CLIENT_ID");
    }

    /// The command line refuses a resource at another address than the server
    /// it talks to, so nobody could sign in with such a setting.
    #[test]
    fn a_resource_the_command_line_would_refuse_is_refused() {
        const SETTING: &str = "AUTH_SLAUTH_RESOURCE";
        let with = |resource: &str| {
            let mut pairs = CLI_ON.to_vec();
            pairs.push((SETTING, resource));
            load(&pairs)
        };
        for other in [
            "https://api.example/parcel",
            "https://parcel.local.stridelabs.ai:8443/api",
            "urn:parcel",
        ] {
            let err = with(other).unwrap_err().to_string();
            assert!(err.contains(&format!("{SETTING}: ")), "{other}: {err}");
        }
        let err = with("https://api.example/parcel").unwrap_err().to_string();
        assert!(err.contains("the command line would refuse"), "{err}");
        // Without the command line the value is as good as it was.
        load(&[(SETTING, "https://api.example/parcel")]).unwrap();
        with("https://parcel.local.stridelabs.ai/api").unwrap();
        with("https://parcel.local.stridelabs.ai/any/path").unwrap();
    }

    /// `parcel login` asks `GET /me` before it keeps a sign-in.
    #[test]
    fn command_line_scopes_need_read_and_not_write() {
        let with = |scopes: &str| {
            let mut pairs = CLI_ON.to_vec();
            pairs.push(("AUTH_SLAUTH_CLI_SCOPES", scopes));
            load(&pairs)
        };
        let err = with("openid offline_access parcel:write")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("AUTH_SLAUTH_CLI_SCOPES: must include parcel:read"),
            "{err}"
        );
        with("openid parcel:read").unwrap();
    }

    /// In dev mode every request is one fixed person, whatever it carries.
    #[test]
    fn command_line_sign_in_needs_oidc() {
        for setting in [
            "CLI_CLIENT_ID",
            "CLI_AUDIENCE",
            "CLI_SCOPES",
            "CLI_REVOKES_ONE",
        ] {
            let setting = format!("AUTH_SLAUTH_{setting}");
            let dev = [("AUTH_MODE", "dev"), (setting.as_str(), "true")];
            let err = load(&dev).unwrap_err().to_string();
            let why = format!("{setting}: command-line sign-in needs AUTH_MODE=oidc");
            assert!(err.contains(&why), "{err}");
        }
    }

    #[test]
    fn mcp_is_off_unless_enabled_and_names_a_provider() {
        assert_eq!(load(&[]).unwrap().mcp, None);

        let c = load(&[("PARCEL_MCP_ENABLED", "true")]).unwrap();
        let mcp = c.mcp.as_ref().expect("enabled");
        assert_eq!(mcp.provider, "slauth");
        assert_eq!(mcp.issuer, "https://auth.local.stridelabs.ai");
        assert_eq!(
            mcp.jwks_url,
            "https://auth.local.stridelabs.ai/.well-known/jwks.json"
        );
        assert_eq!(
            c.mcp_resource_url(),
            "https://parcel.local.stridelabs.ai/mcp"
        );

        let c = load(&[
            ("PARCEL_MCP_ENABLED", "true"),
            ("PARCEL_MCP_JWKS_URL", "https://keys.example/jwks"),
        ])
        .unwrap();
        assert_eq!(c.mcp.unwrap().jwks_url, "https://keys.example/jwks");
        let err = load(&[
            ("PARCEL_MCP_ENABLED", "true"),
            ("PARCEL_MCP_JWKS_URL", "http://keys.example/jwks"),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("must be an https URL"), "{err}");

        let err = load(&[
            ("PARCEL_MCP_ENABLED", "true"),
            ("PARCEL_MCP_PROVIDER", "okta"),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("not one of the configured"), "{err}");
    }

    #[test]
    fn mcp_needs_oidc_and_a_canonical_https_origin() {
        let err = load(&[("PARCEL_MCP_ENABLED", "true"), ("AUTH_MODE", "dev")])
            .unwrap_err()
            .to_string();
        assert!(err.contains("AUTH_MODE=oidc"), "{err}");
        for origin in ["http://localhost:18110", "https://parcel.example:8443"] {
            let err = load(&[
                ("PARCEL_MCP_ENABLED", "true"),
                ("PARCEL_APP_ORIGIN", origin),
            ])
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("https PARCEL_APP_ORIGIN without a port"),
                "{err}"
            );
        }
    }

    #[test]
    fn cookie_keys_differ_by_purpose() {
        let c = Config::default();
        assert_ne!(c.cookie_key("session"), c.cookie_key("login"));
        assert_ne!(c.cookie_key("session"), c.content_signing_key);
    }
}
