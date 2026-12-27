//! The sign-in that `parcel login` keeps and every other command uses, on
//! `stridelabs-login`: its file, its refresh, and what to say when it fails.
//!
//! API calls are blocking and only what is here is async. Each call is run to
//! its end on a runtime of this module's own, between requests and never
//! inside one: a refresh cut off half-way can cost the sign-in.

use std::cell::RefCell;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::{ready, Poll};

use anyhow::{anyhow, Context, Result};
use stridelabs_login::cli::{
    CallbackError, ClientConfig, Credential, DeviceError, Kept, LoginDetails, NotKept, Replaced,
    Session, SessionError, SignInError, SignedIn, SignedOut, StoreError, Tokens,
};
use stridelabs_login::TokenError;
use tokio::runtime::Runtime;

use crate::client::{bundled_roots, CONNECT_TIMEOUT, USER_AGENT};
use crate::config::Settings;
use crate::error::{self, ApiError};

/// One profile's sign-in at one server, whether or not there is one yet.
pub struct SignIn {
    server: String,
    login_command: String,
    http: reqwest::Client,
    session: Session,
    credential: Credential,
    runtime: Runtime,
    /// Waits for Ctrl-C, once something has begun to; `None` when it has come.
    ctrl_c: RefCell<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>,
}

impl SignIn {
    pub fn of(settings: &Settings) -> Result<Self> {
        // As the crate asks: the same roots as the API's client, and a
        // redirect is an answer, never followed with a code or a token. No
        // connection is kept: between two calls the runtime stands still, for as
        // long as a person takes to answer, and nothing would notice that the
        // provider let one go. The code, or the end of a sign-in, would be lost
        // on it.
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .tls_certs_merge(bundled_roots()?)
            .build()
            .context("building the HTTP client")?;
        let session = Session::new(http.clone(), settings.login_file());
        Ok(SignIn {
            server: settings.server_display(),
            login_command: settings.login_command(),
            credential: Credential::stored(session.clone()),
            session,
            http,
            runtime: runtime()?,
            ctrl_c: RefCell::new(Some(Box::pin(pressed_ctrl_c()))),
        })
    }

    /// Run one of the crate's calls to its end.
    pub fn run<F: Future>(&self, call: F) -> F::Output {
        self.runtime.block_on(call)
    }

    /// `ask`, or `None` when Ctrl-C comes before the answer, or came before.
    pub fn unless_ctrl_c<T: Send + 'static>(
        &self,
        ask: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let answer = async {
            let (tell, told) = tokio::sync::oneshot::channel();
            // Not one of the runtime's, which would wait for it at the end.
            std::thread::spawn(move || tell.send(ask()));
            told.await.ok()
        };
        self.run(async {
            tokio::select! {
                // Listen first: one that comes with the question counts too.
                biased;
                () = self.ctrl_c() => None,
                answer = answer => answer,
            }
        })
    }

    /// Ready once the person has pressed Ctrl-C, since this was first waited for:
    /// from then on that doesn't end the command by itself. It is one listener
    /// all along, so one that comes between two waits, as while a code is
    /// exchanged, is there for the next.
    pub async fn ctrl_c(&self) {
        poll_fn(|cx| {
            let mut listening = self.ctrl_c.borrow_mut();
            if let Some(pressed) = listening.as_mut() {
                ready!(pressed.as_mut().poll(cx));
                *listening = None;
            }
            Poll::Ready(())
        })
        .await
    }

    /// Listen for Ctrl-C from here on, before the person is told of it.
    pub async fn listen_for_ctrl_c(&self) {
        tokio::select! {
            biased;
            () = self.ctrl_c() => {}
            () = std::future::ready(()) => {}
        }
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// What to type to sign in here.
    pub fn login_command(&self) -> &str {
        &self.login_command
    }

    /// Whose sign-in is stored, and where it was made. Reads the file only.
    pub fn details(&self) -> Result<Option<LoginDetails>> {
        self.session.login().map_err(|e| self.error(e.into()))
    }

    /// Where the stored sign-in was made, for a sentence that names it.
    pub fn issuer(&self) -> String {
        match self.session.login() {
            Ok(Some(login)) => login.config.issuer().to_string(),
            _ => "the sign-in provider".to_string(),
        }
    }

    /// The tokens for one request.
    pub fn request(&self) -> Tokens<'_> {
        self.credential.request()
    }

    /// Store a new sign-in in the place of the one that is there, or give it
    /// up. `ending` is asked about the one that goes.
    pub fn settle<T>(
        &self,
        new: SignedIn,
        ending: impl Fn(&ClientConfig) -> Replaced,
        agreed: Result<T>,
    ) -> Result<Kept<T>, NotKept<anyhow::Error>> {
        self.run(self.session.settle(new, ending, agreed))
    }

    pub fn sign_out(&self) -> Result<Option<SignedOut>> {
        self.run(self.session.sign_out()).map_err(|e| self.error(e))
    }

    /// The server's 401 to a token that the provider stands by.
    pub fn refused(&self, answer: ApiError) -> anyhow::Error {
        error::auth(format!(
            "{} refused this sign-in: {answer} (run `{}` to sign in again)",
            self.server, self.login_command
        ))
    }

    /// Exit 3 when the sign-in is over; for anything else it is kept, and the
    /// message says what is in the way.
    pub fn error(&self, err: SessionError) -> anyhow::Error {
        let (server, login) = (&self.server, &self.login_command);
        match err {
            SessionError::NotSignedIn => {
                error::auth(format!("not logged in to {server}; run `{login}`"))
            }
            SessionError::Ended => error::auth(format!(
                "the sign-in to {server} has ended; run `{login}` to sign in again"
            )),
            SessionError::Unavailable(why) => {
                anyhow!("{}; you stay logged in", unavailable(&self.issuer(), &why))
            }
            SessionError::Refused { oauth_error, .. }
                if about_the_client(oauth_error.as_deref()) =>
            {
                client_refused(&self.issuer(), server, oauth_error.as_deref())
            }
            SessionError::Refused { why, .. } => {
                anyhow!(
                    "the sign-in could not be renewed at {}: {why}",
                    self.issuer()
                )
            }
            SessionError::Store(why @ StoreError::Unusable { .. }) => {
                error::auth(format!("{why}; run `{login}` to replace it"))
            }
            other => other.into(),
        }
    }

    /// How a new sign-in failed. The provider and the server are named, since
    /// which of them is wrong is what the person has to find out. The provider's
    /// own sentence, if it sent one, is not repeated: anybody can put words there.
    pub fn sign_in_error(&self, config: &ClientConfig, err: SignInError) -> anyhow::Error {
        let (issuer, server) = (config.issuer(), self.server.as_str());
        match err {
            SignInError::Callback(
                why @ (CallbackError::Denied { .. } | CallbackError::Timeout(_)),
            ) => error::auth(why.to_string()),
            SignInError::Callback(CallbackError::Authorization { error, .. })
                if about_the_client(Some(&error)) =>
            {
                client_refused(issuer, server, Some(&error))
            }
            SignInError::Callback(CallbackError::Authorization { error, .. })
                if about_the_resource(Some(&error)) =>
            {
                resource_refused(config, server, &error)
            }
            SignInError::Discovery(why) if why.is_transient() => {
                unavailable(issuer, &why.to_string())
            }
            SignInError::PasswordTooOld { .. } => error::auth(err.to_string()),
            SignInError::Exchange(why) => token_error(issuer, server, why),
            other => anyhow!("could not sign in at {issuer}: {other}"),
        }
    }

    /// [`SignIn::sign_in_error`], for signing in with a code.
    pub fn device_error(&self, config: &ClientConfig, err: DeviceError) -> anyhow::Error {
        let (issuer, server) = (config.issuer(), self.server.as_str());
        match err {
            DeviceError::Denied { .. } | DeviceError::Expired | DeviceError::Stopped { .. } => {
                error::auth(err.to_string())
            }
            DeviceError::AnswerLost { .. } => {
                error::auth(format!("{err}: run `{}` again", self.login_command))
            }
            DeviceError::Refused(why) if about_the_resource(why.oauth_error()) => {
                resource_refused(config, server, why.oauth_error().unwrap_or_default())
            }
            DeviceError::Refused(why) => token_error(issuer, server, why),
            DeviceError::SignIn(why) => self.sign_in_error(config, why),
            other => anyhow!("could not sign in at {issuer}: {other}"),
        }
    }
}

fn token_error(issuer: &str, server: &str, err: TokenError) -> anyhow::Error {
    if about_the_client(err.oauth_error()) {
        client_refused(issuer, server, err.oauth_error())
    } else if err.is_transient() {
        unavailable(issuer, &err.to_string())
    } else {
        anyhow!("could not sign in at {issuer}: {err}")
    }
}

/// RFC 8707's word for a `resource` the provider doesn't know, and the one from
/// a provider that takes no such parameter.
fn about_the_resource(oauth_error: Option<&str>) -> bool {
    matches!(oauth_error, Some("invalid_target" | "invalid_request"))
}

fn resource_refused(config: &ClientConfig, server: &str, oauth_error: &str) -> anyhow::Error {
    anyhow!(
        "{} refused a sign-in for {} ({oauth_error}): this server's resource isn't registered \
         there; tell whoever runs {server}",
        config.issuer(),
        config.resource().unwrap_or(server)
    )
}

fn about_the_client(oauth_error: Option<&str>) -> bool {
    matches!(oauth_error, Some("invalid_client" | "unauthorized_client"))
}

fn client_refused(issuer: &str, server: &str, oauth_error: Option<&str>) -> anyhow::Error {
    anyhow!(
        "{issuer} refused the command-line client of {server} ({}): it isn't registered right \
         there; tell whoever runs {server}",
        oauth_error.unwrap_or_default()
    )
}

/// The address is in it because one that is written wrong looks the same as
/// an outage.
fn unavailable(issuer: &str, why: &str) -> anyhow::Error {
    anyhow!("the sign-in provider {issuer} can't be reached ({why}); try again later")
}

async fn pressed_ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending().await
    }
}

/// What the crate's calls run on.
pub fn runtime() -> Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the sign-in's runtime")
}
