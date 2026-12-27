//! The bearer token a request carries, and where it comes from.
//!
//! [`Api`](crate::client::Api) asks for it anew for each request, so a run may
//! outlast an access token, which lives minutes.

use anyhow::Result;
use stridelabs_login::cli::{self, NotAToken, Tokens};
use stridelabs_login::Secret;

use crate::config::Settings;
use crate::error::{self, ApiError};
use crate::sign_in::{runtime, SignIn};

pub enum Credential {
    /// Signed out. Public parcels can still be read.
    None,
    /// `PARCEL_TOKEN`: sent as it is for this run, whoever issued it.
    Env(cli::Credential),
    /// A new sign-in's token, while the server is asked whether it takes it.
    Trial(cli::Credential),
    /// This profile's sign-in at this server.
    SignIn(Box<SignIn>),
}

impl Credential {
    /// `PARCEL_TOKEN`, then the stored sign-in. An API token that an older
    /// parcel left in `config.toml` is never one.
    pub fn of(settings: &Settings) -> Result<Self> {
        Ok(match &settings.env_token {
            Some(token) => Credential::Env(cli::Credential::given(token.clone()).map_err(
                // Not what is in it: it may be a token with something around it.
                |_| error::auth("PARCEL_TOKEN holds no token: unset it and run `parcel login`"),
            )?),
            None if settings.has_login() => Credential::SignIn(Box::new(SignIn::of(settings)?)),
            None => Credential::None,
        })
    }

    pub fn trial(token: Secret) -> Result<Self, NotAToken> {
        Ok(Credential::Trial(cli::Credential::given(token)?))
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Credential::None)
    }

    /// The tokens for one request: at most two, and none when signed out.
    pub fn request(&self) -> Request<'_> {
        let tokens = match self {
            Credential::None => None,
            Credential::Env(given) | Credential::Trial(given) => Some(given.request()),
            Credential::SignIn(sign_in) => Some(sign_in.request()),
        };
        Request { of: self, tokens }
    }

    /// The server's last word is a 401. It never ends a stored sign-in: only
    /// the provider does that, and a server can be wrong for a while.
    pub fn refused(&self, answer: ApiError) -> anyhow::Error {
        match self {
            Credential::None => error::auth(format!("{answer} (run `parcel login` to sign in)")),
            // Without the server's reason: whatever it is, this is what helps.
            Credential::Env(_) => {
                error::auth("PARCEL_TOKEN was refused: unset it and run `parcel login`")
            }
            Credential::Trial(_) => answer.into(),
            Credential::SignIn(sign_in) => sign_in.refused(answer),
        }
    }
}

/// The tokens for one request, as [`Api`](crate::client::Api) sends it.
pub struct Request<'a> {
    of: &'a Credential,
    tokens: Option<Tokens<'a>>,
}

impl Request<'_> {
    /// The first, and after a 401 to that another, if there is one.
    pub fn next(&mut self) -> Result<Option<Secret>> {
        let Some(tokens) = &mut self.tokens else {
            return Ok(None);
        };
        match self.of {
            Credential::SignIn(sign_in) => sign_in.run(tokens.next()).map_err(|e| sign_in.error(e)),
            _ => Ok(runtime()?.block_on(tokens.next())?),
        }
    }
}
