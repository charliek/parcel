//! The bearer token a request carries, and where it comes from.
//!
//! [`Api`](crate::client::Api) asks for it anew for each request, so a run may
//! outlast an access token, which lives minutes.

use anyhow::Result;
use stridelabs_login::Secret;

use crate::config::Settings;
use crate::error::{self, ApiError};
use crate::sign_in::SignIn;

pub enum Credential {
    /// Signed out. Public parcels can still be read.
    None,
    /// `PARCEL_TOKEN`: sent as it is for this run, whatever it is.
    Env(Secret),
    /// A new sign-in's token, while the server is asked whether it takes it.
    Trial(Secret),
    /// This profile's sign-in at this server.
    SignIn(SignIn),
}

impl Credential {
    /// `PARCEL_TOKEN`, then the stored sign-in. An API token that an older
    /// parcel left in `config.toml` is never one.
    pub fn of(settings: &Settings) -> Result<Self> {
        Ok(match &settings.env_token {
            Some(token) => Credential::Env(token.clone()),
            None if settings.has_login() => Credential::SignIn(SignIn::of(settings)?),
            None => Credential::None,
        })
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Credential::None)
    }

    /// The token for the next request.
    pub fn token(&self) -> Result<Option<Secret>> {
        match self {
            Credential::None => Ok(None),
            Credential::Env(token) | Credential::Trial(token) => Ok(Some(token.clone())),
            Credential::SignIn(sign_in) => sign_in.access_token().map(Some),
        }
    }

    /// Another token to send a request with once more, after the server
    /// answered 401 to `refused`; `None` when there is no other.
    pub fn after_refusal(&self, refused: &Secret) -> Result<Option<Secret>> {
        match self {
            Credential::SignIn(sign_in) => sign_in.access_token_after_refusal(refused).map(Some),
            _ => Ok(None),
        }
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
