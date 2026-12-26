//! A thin blocking client for `/api/v1`.
//!
//! Every JSON call returns both the typed value and the raw body, so `--json`
//! can print exactly what the server sent while the human output uses the
//! shared `parcel_types` structs.

use std::cell::OnceCell;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use parcel_types::ServerInfo;
use reqwest::blocking::{multipart::Form, Client, RequestBuilder, Response};
use reqwest::redirect::{Attempt, Policy};
use reqwest::{Certificate, Method, StatusCode, Url};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::Serialize;
use stridelabs_login::Secret;

use crate::config::server_string;
use crate::credential::Credential;
use crate::error::ApiError;

/// Small JSON calls. Uploads and downloads get [`TRANSFER_TIMEOUT`].
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const USER_AGENT: &str = concat!("parcel-cli/", env!("CARGO_PKG_VERSION"));
const MAX_REDIRECTS: usize = 10;

/// Mozilla's roots, to add to the OS trust store (mkcert, corporate roots), so
/// a container without a CA bundle still reaches a public server.
pub fn bundled_roots() -> Result<Vec<Certificate>> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|der| Certificate::from_der(der))
        .collect::<Result<_, _>>()
        .context("loading the bundled root certificates")
}

/// Redirects are followed at the server itself and nowhere else: the bearer
/// token is for that server, and not for the same host without TLS either.
fn same_origin_only(attempt: Attempt) -> reqwest::redirect::Action {
    if attempt.previous().len() > MAX_REDIRECTS {
        attempt.error("too many redirects")
    } else if attempt.previous()[0].origin() == attempt.url().origin() {
        attempt.follow()
    } else {
        attempt.stop()
    }
}

/// A decoded JSON response plus the bytes it came from.
pub struct Fetched<T> {
    pub value: T,
    pub raw: Vec<u8>,
}

pub struct Api {
    http: Client,
    base: Url,
    credential: Credential,
    /// `GET /info`, read at most once per run.
    info: OnceCell<ServerInfo>,
}

impl Api {
    pub fn new(base: &Url, credential: Credential) -> Result<Self> {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(None)
            .redirect(Policy::custom(same_origin_only))
            .tls_certs_merge(bundled_roots()?)
            .build()
            .context("building the HTTP client")?;
        Ok(Api {
            http,
            base: base.clone(),
            credential,
            info: OnceCell::new(),
        })
    }

    /// The server's description (limits, features), fetched on first use
    /// and kept for the rest of the run.
    pub fn server_info(&self) -> Result<&ServerInfo> {
        if let Some(info) = self.info.get() {
            return Ok(info);
        }
        let info = self
            .get::<ServerInfo>(self.endpoint(["info"]))
            .context("reading the server's description")?
            .value;
        Ok(self.info.get_or_init(|| info))
    }

    /// Whether the server lists `feature` (one of `parcel_types::FEATURES`).
    pub fn has_feature(&self, feature: &str) -> Result<bool> {
        Ok(self.server_info()?.features.iter().any(|f| f == feature))
    }

    /// Refuse to send a parameter the server doesn't know: an older server
    /// ignores unknown query parameters (`list --tag` would quietly list
    /// everything) and refuses unknown metadata fields with a vaguer error.
    /// `what` completes "this server doesn't support … yet".
    pub fn require_feature(&self, feature: &str, what: &str) -> Result<()> {
        if !self.has_feature(feature)? {
            bail!("this server doesn't support {what} yet (it is older than this CLI)");
        }
        Ok(())
    }

    pub fn has_token(&self) -> bool {
        !self.credential.is_none()
    }

    /// `<base>/api/v1/<segments…>`, each segment percent-encoded on its own
    /// (so a published path's `/` separators become real segments only when
    /// the caller splits them).
    pub fn endpoint<'a>(&self, segments: impl IntoIterator<Item = &'a str>) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("server URLs are http(s) and always have a path")
            .pop_if_empty()
            .extend(["api", "v1"])
            .extend(segments);
        url
    }

    /// Send what `build` makes, turning transport failures and non-2xx
    /// statuses into errors. `build` is called again for a second try: a body
    /// that is read as it is sent can't be sent twice.
    fn send(&self, build: impl Fn(&Client) -> Result<RequestBuilder>) -> Result<Response> {
        let attempt = |token: Option<&Secret>| {
            let mut request = build(&self.http)?;
            if let Some(token) = token {
                request = request.bearer_auth(token.expose());
            }
            request.send().map_err(|e| self.transport_error(e))
        };
        let token = self.credential.token()?;
        let mut response = attempt(token.as_ref())?;
        if response.status() == StatusCode::UNAUTHORIZED {
            if let Some(refused) = &token {
                // Once: a second 401 is believed.
                if let Some(another) = self.credential.after_refusal(refused)? {
                    response = attempt(Some(&another))?;
                }
            }
        }
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let server = server_string(&self.base);
        if status.is_redirection() {
            let to = response.headers().get(reqwest::header::LOCATION);
            let to = to.and_then(|to| self.base.join(to.to_str().ok()?).ok());
            let to = to.map_or("another address".into(), |to| {
                to.origin().ascii_serialization()
            });
            bail!("{server} sent the request on to {to}, which was not followed; if that is the right server, name it with --server");
        }
        let body = response.bytes().map(|b| b.to_vec()).unwrap_or_default();
        let answer = ApiError::from_response(status.as_u16(), &body);
        Err(if status == StatusCode::UNAUTHORIZED {
            self.credential.refused(answer)
        } else {
            answer.into()
        })
    }

    /// [`Api::send`] for a small JSON call.
    fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        with: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Fetched<T>> {
        let response = self.send(|http| {
            let request = http.request(method.clone(), url.clone());
            Ok(with(request.timeout(REQUEST_TIMEOUT)))
        })?;
        self.decode(response)
    }

    fn transport_error(&self, err: reqwest::Error) -> anyhow::Error {
        let server = server_string(&self.base);
        if err.is_timeout() {
            anyhow::anyhow!("request to {server} timed out")
        } else if err.is_connect() {
            anyhow::Error::new(err).context(format!("could not connect to {server}"))
        } else {
            anyhow::Error::new(err).context(format!("request to {server} failed"))
        }
    }

    fn decode<T: DeserializeOwned>(&self, response: Response) -> Result<Fetched<T>> {
        let url = response.url().clone();
        let raw = response
            .bytes()
            .map_err(|e| self.transport_error(e))?
            .to_vec();
        let value = serde_json::from_slice(&raw).with_context(|| {
            format!(
                "unexpected response from {} (is this a Parcel server?)",
                url.path()
            )
        })?;
        Ok(Fetched { value, raw })
    }

    pub fn get<T: DeserializeOwned>(&self, url: Url) -> Result<Fetched<T>> {
        self.call(Method::GET, url, |request| request)
    }

    pub fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        url: Url,
        body: &B,
    ) -> Result<Fetched<T>> {
        self.call(Method::POST, url, |request| request.json(body))
    }

    /// POST with no body (e.g. restore). The length is stated by hand: hyper
    /// sends none for an empty body, and over HTTP/1.1 Google's front end
    /// (production's Cloud Run) answers a POST without one with a 411.
    pub fn post_empty<T: DeserializeOwned>(&self, url: Url) -> Result<Fetched<T>> {
        self.call(Method::POST, url, |request| {
            request.header(reqwest::header::CONTENT_LENGTH, 0)
        })
    }

    pub fn patch<B: Serialize, T: DeserializeOwned>(
        &self,
        url: Url,
        body: &B,
    ) -> Result<Fetched<T>> {
        self.call(Method::PATCH, url, |request| request.json(body))
    }

    pub fn put<B: Serialize, T: DeserializeOwned>(&self, url: Url, body: &B) -> Result<Fetched<T>> {
        self.call(Method::PUT, url, |request| request.json(body))
    }

    /// PUT/PATCH a body that is already JSON text (a data value, kept exactly
    /// as the user wrote it rather than re-serialized with sorted keys).
    pub fn send_json_text<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        content_type: &'static str,
        body: Vec<u8>,
    ) -> Result<Fetched<T>> {
        self.call(method, url, |request| {
            request
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(body.clone())
        })
    }

    pub fn delete(&self, url: Url) -> Result<()> {
        self.send(|http| Ok(http.delete(url.clone()).timeout(REQUEST_TIMEOUT)))?;
        Ok(())
    }

    /// POST a form, which `form` makes anew for each try: its files are read
    /// as they are sent.
    ///
    /// The token is tried on a small request first. A server may refuse one
    /// without reading what follows, and this client then reports the body it
    /// couldn't finish, not the 401: too late to renew the token, and nothing
    /// that says so.
    pub fn upload<T: DeserializeOwned>(
        &self,
        url: Url,
        form: impl Fn() -> Result<Form>,
    ) -> Result<Fetched<T>> {
        if self.has_token() {
            self.get::<IgnoredAny>(self.endpoint(["me"]))?;
        }
        let response = self.send(|http| {
            let request = http.post(url.clone()).multipart(form()?);
            Ok(request.timeout(TRANSFER_TIMEOUT))
        })?;
        self.decode(response)
    }

    /// GET a raw file; the caller streams the body.
    pub fn download(&self, url: Url) -> Result<Response> {
        self.send(|http| Ok(http.get(url.clone()).timeout(TRANSFER_TIMEOUT)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_encoded_endpoints() {
        let api = Api::new(
            &Url::parse("http://localhost:8106").unwrap(),
            Credential::None,
        )
        .unwrap();
        let url = api.endpoint(["parcels", "abcdefghijkm"]);
        assert_eq!(
            url.as_str(),
            "http://localhost:8106/api/v1/parcels/abcdefghijkm"
        );

        let path = "assets/my file#1?.js";
        let url = api.endpoint(
            ["parcels", "abcdefghijkm", "versions", "latest", "files"]
                .into_iter()
                .chain(path.split('/')),
        );
        assert_eq!(
            url.as_str(),
            "http://localhost:8106/api/v1/parcels/abcdefghijkm/versions/latest/files/assets/my%20file%231%3F.js"
        );

        let prefixed = Api::new(
            &Url::parse("https://example.com/parcel").unwrap(),
            Credential::None,
        )
        .unwrap();
        assert_eq!(
            prefixed.endpoint(["me"]).as_str(),
            "https://example.com/parcel/api/v1/me"
        );
    }
}
