//! `login`, `logout`, `whoami`, `handle`.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use parcel_types::slugs::normalize_handle;
use parcel_types::{CliSignIn, Me, ServerInfo, UpdateMeRequest};
use reqwest::Url;
use serde::Serialize;
use stridelabs_login::cli::{
    begin_device, begin_pasted, local_browser, sign_in, Account, BrowserOpener, CallbackError,
    ClientConfig, DeviceError, ListenerOptions, NotRevoked, Pages, Replaced, SignInError, SignedIn,
    SystemOpener,
};

use super::{ask, authed_api, confirm};
use crate::cli::{HandleArgs, LoginArgs};
use crate::client::Api;
use crate::config::{shell_quoted, Settings};
use crate::credential::Credential;
use crate::error::{self, ApiError, CliError, EXIT_AUTH, EXIT_ERROR};
use crate::output::{self, format_size, inline};
use crate::sign_in::SignIn;

/// The provider asks for the password again unless it was given this recently:
/// a login lasts for as long as it is used, so it should start from one.
const PASSWORD_AGE: Duration = Duration::from_secs(15 * 60);

/// Sign in, ask whether it is the right account, ask the server whether it
/// takes that person, and only then store it; an older parcel's API token goes
/// last. Whatever stops this on the way leaves what was there before.
pub fn login(mut settings: Settings, args: &LoginArgs) -> Result<()> {
    if settings.env_token.is_some() {
        eprintln!("warning: PARCEL_TOKEN is set and will keep overriding this login");
    }
    warn_if_plaintext(&settings);

    let server = settings.server_display();
    let api = Api::new(&settings.server, Credential::None)?;
    let info = api.server_info()?;
    if info.auth.mode == "dev" {
        return output::print(&format!(
            "{server} runs without sign-in (AUTH_MODE=dev): no login is needed. Set PARCEL_TOKEN \
             to anything and every command works.\n"
        ));
    }
    let offer = offer(info, args.provider.as_deref())?;
    let config = client_config(offer, &settings.server)?;
    let place = Here::look();
    let way = Way::choose(args, &place)?;

    let here = SignIn::of(&settings)?;
    let signed_in = way.sign_in(&here, &config, args, &place)?;
    // From here on, whatever goes wrong has to give the new sign-in up: dropped,
    // it would live on at the provider with nobody holding it.
    let account = describe(&signed_in.account);
    if args.yes {
        say(&format!("Signed in at {} as {account}.", config.issuer()));
    } else if !confirm(&format!(
        "Signed in at {} as {account}. Use this account at {server}?",
        config.issuer()
    ))
    // An answer that can't be read is no yes.
    .unwrap_or(false)
    {
        give_up(&here, info, config.issuer(), signed_in);
        return Err(error::auth("the login was cancelled; nothing was changed"));
    }

    let trial = Credential::Trial(signed_in.access_token().clone());
    let asked =
        Api::new(&settings.server, trial).and_then(|api| api.get::<Me>(api.endpoint(["me"])));
    let me = match asked {
        Ok(me) => me.value,
        Err(err) => {
            give_up(&here, info, config.issuer(), signed_in);
            return Err(not_taken(&server, err));
        }
    };

    keep(&here, info, config.issuer(), signed_in)?;
    let saved = settings.update_profile(|profile| {
        profile.server = Some(server.clone());
        profile.token = None;
    });
    saved.with_context(|| format!("signed in to {server}, but the settings could not be saved"))?;
    output::print(&format!("Logged in to {server} as {}\n", inline(&me.email)))
}

/// Tell the person something while a new sign-in is in hand. `eprintln!` would
/// end the command there when nobody reads any more (`parcel login … 2>&1 |
/// head`), and lose the sign-in.
fn say(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

/// The provider to sign in at, by what the server says of itself.
fn offer<'a>(info: &'a ServerInfo, wanted: Option<&str>) -> Result<&'a CliSignIn> {
    if !info.features.iter().any(|f| f == "cli-sign-in") {
        bail!("this server is too old for this parcel: it has no command-line sign-in at its provider");
    }
    let offers: Vec<_> = info
        .auth
        .providers
        .iter()
        .filter_map(|p| Some((p, p.cli.as_ref()?)))
        .collect();
    let named = offers.iter().find(|(p, _)| Some(p.id.as_str()) == wanted);
    match (&offers[..], wanted, named) {
        ([], ..) => bail!("this server doesn't offer command-line sign-in"),
        (_, Some(_), Some((_, cli))) | ([(_, cli)], None, _) => Ok(cli),
        (_, wanted, _) => {
            let list: Vec<String> = offers
                .iter()
                .map(|(p, _)| format!("{} ({})", inline(&p.id), inline(&p.label)))
                .collect();
            let list = list.join(", ");
            Err(error::usage(match wanted {
                Some(id) => {
                    format!("this server has no provider {id:?} to sign in at; it has {list}")
                }
                None => format!(
                    "this server has several sign-in providers: pass --provider with one of {list}"
                ),
            }))
        }
    }
}

/// What `/info` says is only the server's word. The addresses and the client's
/// id are checked by `ClientConfig`; whom the token is for is checked here.
///
/// A resource is always named, and always this server's own. A server could
/// otherwise have the provider issue a token for another one, and be handed it:
/// by naming that one, or by naming none, since a provider may then choose for
/// itself what the token is good for.
fn client_config(offer: &CliSignIn, server: &Url) -> Result<ClientConfig> {
    let set_up_wrong = |e| anyhow!("this server's command-line sign-in is set up wrong: {e}");
    let config = ClientConfig::new(&offer.issuer, &offer.client_id, &offer.scopes)
        .map_err(set_up_wrong)?
        .with_max_age(PASSWORD_AGE);
    let resource = match &offer.resource {
        Some(resource) => resource.clone(),
        // From the address the person chose, not from anything `/info` says.
        None => format!("{}/api", server.origin().ascii_serialization()),
    };
    if !Url::parse(&resource).is_ok_and(|r| r.origin() == server.origin()) {
        bail!(
            "refusing to sign in: {} asks for a sign-in to {}, which is another server",
            crate::config::server_string(server),
            inline(&resource)
        );
    }
    config.with_resource(resource).map_err(set_up_wrong)
}

/// Where this command runs.
struct Here {
    /// Somebody can read a question here and answer it.
    terminal: bool,
    /// A browser opened here is one they see.
    browser: bool,
}

impl Here {
    fn look() -> Self {
        let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        Here {
            terminal,
            browser: terminal && local_browser(|name| std::env::var(name).ok()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// The browser on this machine.
    Browser,
    /// A short code, typed into a browser anywhere.
    Code,
    /// A browser anywhere, whose last address is pasted here.
    Paste,
}

impl Way {
    fn choose(args: &LoginArgs, here: &Here) -> Result<Self> {
        let named = args.device || args.no_browser;
        if !here.terminal && !(named && args.yes) {
            return Err(error::auth(
                "there is no terminal here to sign in from: run `parcel login` in one yourself \
                 (or pass --yes with --device or --no-browser)",
            ));
        }
        Ok(if args.no_browser {
            Way::Paste
        } else if args.device || !here.browser {
            Way::Code
        } else {
            Way::Browser
        })
    }

    fn sign_in(
        self,
        here: &SignIn,
        config: &ClientConfig,
        args: &LoginArgs,
        place: &Here,
    ) -> Result<SignedIn> {
        let issuer = config.issuer();
        if self == Way::Browser {
            let opener = |url: &str| {
                // First, since the opener watches the browser start for a moment.
                // One that was started can still show nothing.
                eprintln!(
                    "Opening your browser to sign in at {issuer}. If none opens, open this \
                     address on this machine:\n\n  {url}\n"
                );
                SystemOpener.open(url)?;
                eprintln!(
                    "Waiting for you to sign in (Ctrl-C to cancel; for a browser elsewhere, use \
                     --no-browser)…"
                );
                Ok(())
            };
            let options = ListenerOptions::new(Pages::new("Parcel"));
            match here.run(sign_in(here.http(), config, &opener, &options)) {
                Err(SignInError::Opener(why)) => {
                    eprintln!(
                        "note: could not open a browser ({why}), and the address above no longer \
                         works"
                    );
                }
                done => return done.map_err(|e| here.sign_in_error(config, e)),
            }
        }
        if self != Way::Paste {
            match here.run(begin_device(here.http(), config)) {
                Ok(pending) => {
                    eprintln!(
                        "To sign in, open this address in any browser and type the code:\n\n  \
                         {}\n  {}\n\nThe code is good for {}. Waiting for you to approve it \
                         (Ctrl-C to cancel)…",
                        pending.verification_uri(),
                        pending.user_code(),
                        minutes(pending.expires_in())
                    );
                    return here
                        .run(pending.wait())
                        .map_err(|e| here.device_error(config, e));
                }
                // Nobody asked for a code, so nobody misses it.
                Err(DeviceError::NotOffered) if !args.device => {}
                // Nobody is there to paste, and an agent's stdin may stay open
                // for ever: say what helps, and don't wait.
                Err(why @ (DeviceError::NotOffered | DeviceError::ClientNotAllowed))
                    if !place.terminal =>
                {
                    let provider = args.provider.as_ref().map(|id| {
                        // Without it the advice would end at "several providers".
                        format!(" --provider {}", shell_quoted(id))
                    });
                    return Err(error::auth(format!(
                        "{why} ({issuer}): run `{}{} --no-browser` in a terminal yourself",
                        here.login_command(),
                        provider.unwrap_or_default()
                    )));
                }
                Err(why @ (DeviceError::NotOffered | DeviceError::ClientNotAllowed)) => {
                    eprintln!("note: {why} ({issuer}): paste an address instead");
                }
                Err(e) => return Err(here.device_error(config, e)),
            }
        }
        paste(here, config)
    }
}

fn paste(here: &SignIn, config: &ClientConfig) -> Result<SignedIn> {
    let failed = |e| here.sign_in_error(config, e);
    let pending = here
        .run(begin_pasted(here.http(), config))
        .map_err(failed)?;
    eprintln!(
        "To sign in, open this address in any browser:\n\n  {}\n\nIt ends on a page that can't be \
         shown, which is expected: copy that page's whole address and paste it here.",
        pending.authorize_url().expose()
    );
    let code = loop {
        let Some(address) = ask("Address: ")? else {
            return Err(error::auth("no address was pasted; nothing was changed"));
        };
        if address.is_empty() {
            continue;
        }
        match pending.read_address(&address) {
            Ok(code) => break code,
            Err(why @ (CallbackError::NotTheAddress(_) | CallbackError::OtherSignIn)) => {
                eprintln!("{why}: try again");
            }
            Err(why) => return Err(failed(why.into())),
        }
    };
    here.run(pending.exchange(code)).map_err(failed)
}

/// Give up a new sign-in. Where ending one ends others too (Keycloak), only
/// `logout` ends any: this one could take the login that is to stay with it.
fn give_up(here: &SignIn, info: &ServerInfo, issuer: &str, signed_in: SignedIn) {
    let ended = match ending(info, issuer) {
        Replaced::Revoke => here.discard(signed_in),
        Replaced::Leave => {
            signed_in.leave();
            Err(NotRevoked::Left)
        }
    };
    if let Err(why) = ended {
        say_it_lives_on("the new sign-in", issuer, &why);
    }
}

/// Store a new sign-in in the place of the login that is there, if any.
fn keep(here: &SignIn, info: &ServerInfo, issuer: &str, signed_in: SignedIn) -> Result<()> {
    match here.adopt(signed_in, |made| ending(info, made.issuer())) {
        Ok(done) => {
            if let Some(why) = done.not_revoked {
                let old = done.replaced.as_ref();
                let at = old.map_or("its provider", |old| old.config.issuer());
                say_it_lives_on("the login this one replaces", at, &why);
            }
            Ok(())
        }
        Err(failed) => {
            if let Some(why) = failed.not_revoked {
                say_it_lives_on("the new sign-in", issuer, &why);
            }
            Err(here.error(failed.why.into()))
        }
    }
}

/// What may be done with a sign-in made at `issuer` that nobody holds any more:
/// it is ended only where the server says that this ends no other. A provider
/// that the server doesn't offer (any more), or of which it says both, may be
/// one where it does.
fn ending(info: &ServerInfo, issuer: &str) -> Replaced {
    let offers = info.auth.providers.iter().filter_map(|p| p.cli.as_ref());
    let mut offers = offers.filter(|cli| cli.issuer == issuer).peekable();
    if offers.peek().is_some() && offers.all(|cli| cli.revokes_one) {
        Replaced::Revoke
    } else {
        Replaced::Leave
    }
}

fn say_it_lives_on(which: &str, issuer: &str, why: &NotRevoked) {
    say(&match why {
        NotRevoked::Left => format!(
            "note: {which} was not ended at {issuer}, since that could end others; it is left to \
             run out"
        ),
        why => {
            format!("note: {which} could not be ended at {issuer} ({why}); it runs out by itself")
        }
    });
}

/// The server's reason for not taking a sign-in the provider gave.
fn not_taken(server: &str, err: anyhow::Error) -> anyhow::Error {
    match err.downcast_ref::<ApiError>() {
        Some(answer) => CliError {
            // Nobody is logged in by this, and nothing that was named is missing:
            // a 404 is not exit 4 here.
            code: match answer.exit_code() {
                EXIT_AUTH => EXIT_AUTH,
                _ => EXIT_ERROR,
            },
            message: format!("{server} did not take this sign-in: {answer}; nothing was changed"),
        }
        .into(),
        None => err.context("the login was not completed, and nothing was changed"),
    }
}

/// An account as one line shows it, with the name too: two accounts of one
/// person may differ in only one of them. The crate has cleaned the words.
fn describe(account: &Account) -> String {
    match (&account.name, &account.email) {
        (Some(name), Some(email)) if name != email => format!("{name} <{email}>"),
        (_, Some(one)) | (Some(one), None) => one.clone(),
        (None, None) => account.subject.clone(),
    }
}

/// How long a code is good for, as a person reads it.
fn minutes(left: Duration) -> String {
    match left.as_secs() {
        0..60 => "less than a minute".into(),
        60 => "a minute".into(),
        seconds => format!("{} minutes", seconds.div_ceil(60)),
    }
}

/// Tokens are bearer credentials; say so when one is about to cross a
/// network in the clear.
fn warn_if_plaintext(settings: &Settings) {
    let url = &settings.server;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() == "http" && !loopback {
        eprintln!(
            "warning: {} is plain http; your access tokens will be sent unencrypted",
            settings.server_display()
        );
    }
}

pub fn logout(mut settings: Settings) -> Result<()> {
    let server = settings.server_display();
    let here = SignIn::of(&settings)?;
    // Read before it goes; a file that can't be read is removed all the same.
    let issuer = here.issuer();
    let signed_out = here.sign_out()?;
    if let Some(why) = signed_out.as_ref().and_then(|out| out.not_revoked.as_ref()) {
        eprintln!(
            "warning: logged out here, but the sign-in could not be ended at {issuer} ({why}): \
             end it there, or it lasts until it runs out"
        );
    }
    let old_token = settings.has_old_token();
    if old_token {
        settings.update_profile(|profile| profile.token = None)?;
        eprintln!(
            "note: removed the API token an older parcel saved in {}. It was not revoked: if \
             its server still accepts such tokens, do that on the web app's Tokens page",
            settings.store.path().display()
        );
    }
    output::print(&if signed_out.is_some() || old_token {
        format!("Logged out of {server}\n")
    } else {
        format!(
            "Not logged in to {server} (profile {:?})\n",
            settings.profile
        )
    })?;
    if settings.env_token.is_some() {
        eprintln!("note: PARCEL_TOKEN is still set in the environment; unset it to stop using it");
    }
    Ok(())
}

pub fn whoami(settings: &Settings, json: bool) -> Result<()> {
    let api = authed_api(settings)?;
    let me = api.get::<Me>(api.endpoint(["me"]))?;
    if json {
        return output::print_json(&me.raw);
    }
    let Me {
        email,
        name,
        usage,
        limits,
        ..
    } = me.value;
    let mut out = String::new();
    if name.trim().is_empty() || name == email {
        out.push_str(&format!("{}\n", inline(&email)));
    } else {
        out.push_str(&format!("{} <{}>\n", inline(&name), inline(&email)));
    }
    out.push_str(&format!("server:  {}\n", settings.server_display()));
    let quota = if limits.user_quota_bytes > 0 {
        format!(" of {}", format_size(limits.user_quota_bytes))
    } else {
        String::new()
    };
    out.push_str(&format!(
        "storage: {}{quota} ({} parcels, {} versions)\n",
        format_size(usage.stored_bytes),
        usage.parcel_count,
        usage.version_count
    ));
    output::print(&out)
}

/// `handle --json`.
#[derive(Serialize)]
struct HandleJson {
    handle: String,
    /// The handle before this change (links with it keep working).
    #[serde(skip_serializing_if = "Option::is_none")]
    previous: Option<String>,
}

pub fn handle(settings: &Settings, args: HandleArgs) -> Result<()> {
    let wanted = match &args.handle {
        Some(raw) => Some(normalize_handle(raw).map_err(|e| error::usage(e.to_string()))?),
        None => None,
    };
    let api = authed_api(settings)?;
    api.require_feature("slugs", "handles")?;
    let current = api.get::<Me>(api.endpoint(["me"]))?.value.handle;
    let (handle, previous) = match wanted {
        Some(new) if new != current => {
            let me = api
                .patch::<_, Me>(api.endpoint(["me"]), &UpdateMeRequest { handle: Some(new) })?
                .value;
            (me.handle, Some(current))
        }
        _ => (current, None),
    };
    if args.json {
        let body = HandleJson { handle, previous };
        return output::print_json(&serde_json::to_vec(&body)?);
    }
    // Clean URLs live on the web app's origin (already read for the feature check).
    let app = api
        .server_info()?
        .app_origin
        .trim_end_matches('/')
        .to_string();
    let example = format!("{app}/@{handle}/<slug>");
    output::print(&match previous {
        Some(old) => format!(
            "Your handle is now @{handle} (was @{old}); links with @{old} keep working.\n\
             Clean URLs: {example}\n"
        ),
        None => format!("@{handle}\nClean URLs: {example}\n"),
    })
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    use super::*;

    fn args(argv: &[&str]) -> LoginArgs {
        use clap::Parser;
        let argv = ["parcel", "login"].iter().chain(argv);
        match crate::cli::Cli::try_parse_from(argv).unwrap().command {
            crate::cli::Command::Login(args) => args,
            _ => unreachable!(),
        }
    }

    #[test]
    fn the_way_follows_the_flags_and_the_place() {
        let choose = |argv: &[&str], terminal, browser| {
            Way::choose(&args(argv), &Here { terminal, browser }).map_err(|e| error::exit_code(&e))
        };
        for (argv, way) in [
            (&[][..], Way::Browser),
            (&["--yes"], Way::Browser),
            (&["--device"], Way::Code),
            (&["--no-browser"], Way::Paste),
        ] {
            assert_eq!(choose(argv, true, true), Ok(way), "{argv:?}");
        }
        assert_eq!(choose(&[], true, false), Ok(Way::Code));
        assert_eq!(choose(&["--no-browser"], true, false), Ok(Way::Paste));
        for argv in [&[][..], &["--yes"], &["--device"], &["--no-browser"]] {
            assert_eq!(
                choose(argv, false, false),
                Err(error::EXIT_AUTH),
                "{argv:?}"
            );
        }
        assert_eq!(choose(&["--yes", "--device"], false, false), Ok(Way::Code));
        assert_eq!(
            choose(&["--yes", "--no-browser"], false, false),
            Ok(Way::Paste)
        );
    }

    #[test]
    fn an_account_is_shown_with_all_that_is_known_of_it() {
        let shown = |name: Option<&str>, email: Option<&str>| {
            describe(&Account {
                subject: "u-1".into(),
                email: email.map(String::from),
                name: name.map(String::from),
            })
        };
        let ada = Some("ada@example.com");
        assert_eq!(shown(Some("Ada"), ada), "Ada <ada@example.com>");
        assert_eq!(shown(ada, ada), "ada@example.com");
        assert_eq!(shown(None, ada), "ada@example.com");
        assert_eq!(shown(Some("Ada"), None), "Ada");
        assert_eq!(shown(None, None), "u-1");
    }

    #[test]
    fn the_life_of_a_code_is_in_whole_minutes() {
        for (seconds, said) in [
            (0, "less than a minute"),
            (59, "less than a minute"),
            (60, "a minute"),
            (61, "2 minutes"),
            (599, "10 minutes"),
        ] {
            assert_eq!(minutes(Duration::from_secs(seconds)), said);
        }
    }

    fn cli(resource: Option<&str>) -> CliSignIn {
        CliSignIn {
            issuer: "https://auth.example".into(),
            client_id: "parcel-cli".into(),
            scopes: "openid parcel:read".into(),
            resource: resource.map(String::from),
            revokes_one: true,
        }
    }

    fn info(providers: &[(&str, bool)], feature: bool) -> ServerInfo {
        let providers: Vec<_> = providers
            .iter()
            .map(|(id, has_cli)| {
                let of = CliSignIn {
                    client_id: id.to_string(),
                    ..cli(None)
                };
                serde_json::json!({
                    "id": id,
                    "label": format!("{id}\u{1b}[2J\nerror: x"),
                    "cli": has_cli.then_some(of),
                })
            })
            .collect();
        let features: &[&str] = if feature { &["cli-sign-in"] } else { &["tags"] };
        serde_json::from_value(serde_json::json!({
            "name": "parcel", "version": "0.3.0", "app_origin": "", "content_origin": "",
            "auth": {"mode": "oidc", "providers": providers}, "allow_public": true,
            "limits": {
                "max_entry_bytes": 1, "max_file_bytes": 1, "max_upload_bytes": 1,
                "max_files_per_upload": 1, "max_files_per_version": 1, "max_version_bytes": 1,
                "user_quota_bytes": 1,
            },
            "allowed_extensions": [], "features": features,
        }))
        .unwrap()
    }

    #[test]
    fn the_provider_is_the_only_one_or_the_named_one() {
        let pick = |providers: &[(&str, bool)], feature, wanted| {
            offer(&info(providers, feature), wanted)
                .map(|cli| cli.client_id.clone())
                .map_err(|e| (error::exit_code(&e), e.to_string()))
        };
        let two = [("okta", true), ("web-only", false), ("kc", true)];
        assert_eq!(
            pick(&[("a", false), ("b", true)], true, None),
            Ok("b".into())
        );
        assert_eq!(pick(&two, true, Some("kc")), Ok("kc".into()));
        for wanted in [None, Some("web-only"), Some("nope")] {
            let (code, message) = pick(&two, true, wanted).unwrap_err();
            assert_eq!(code, error::EXIT_USAGE);
            assert!(
                message.contains("okta (") && message.contains("kc ("),
                "{message}"
            );
            assert!(!message.contains(char::is_control), "{message:?}");
        }
        let (code, message) = pick(&[("a", false)], true, None).unwrap_err();
        assert_eq!(
            (code, message.as_str()),
            (1, "this server doesn't offer command-line sign-in")
        );
        let (code, message) = pick(&[("a", true)], false, None).unwrap_err();
        assert_eq!(code, 1);
        assert!(
            message.starts_with("this server is too old for this parcel"),
            "{message}"
        );
    }

    #[test]
    fn a_sign_in_is_ended_where_its_own_provider_ends_no_other() {
        let mut offered = info(&[("one", true), ("web-only", false), ("all", true)], true);
        for provider in &mut offered.auth.providers {
            if let Some(cli) = &mut provider.cli {
                cli.issuer = provider.id.clone();
                cli.revokes_one = provider.id == "one";
            }
        }
        assert_eq!(ending(&offered, "one"), Replaced::Revoke);
        for issuer in ["all", "web-only", "no longer offered"] {
            assert_eq!(ending(&offered, issuer), Replaced::Leave, "{issuer}");
        }
        // No server of ours offers one twice, but this one is only its word.
        for provider in &mut offered.auth.providers {
            if let Some(cli) = &mut provider.cli {
                cli.issuer = "both".into();
            }
        }
        assert_eq!(ending(&offered, "both"), Replaced::Leave, "true, false");
        offered.auth.providers.reverse();
        assert_eq!(ending(&offered, "both"), Replaced::Leave, "false, true");
    }

    /// The library warns of a sign-in that is dropped with nothing decided about
    /// it. One given up on purpose isn't that.
    #[test]
    fn a_sign_in_left_on_purpose_is_not_one_that_was_dropped() {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::util::SubscriberInitExt;
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);
        impl Write for Log {
            fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend(line);
                Ok(line.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone());
        let _logging = subscriber.set_default();
        let warnings = || {
            let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
            log.matches("neither kept nor ended").count()
        };

        let dir = tempfile::tempdir().unwrap();
        let store = crate::config::ConfigStore::new(dir.path());
        let server = Some("https://parcel.example");
        let settings = Settings::resolve(server, "default", None, store).unwrap();
        let here = SignIn::of(&settings).unwrap();

        // A provider where a code is approved at once.
        let provider = here.run(MockServer::start());
        let issuer = provider.uri();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.unwrap().as_secs();
        let claims = serde_json::json!({
            "iss": issuer, "aud": "parcel-cli", "sub": "u-1", "email": "ada@example.com",
            "iat": now, "exp": now + 300,
        });
        let id_token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        for (at, answer) in [
            (
                "/.well-known/openid-configuration",
                serde_json::json!({
                    "issuer": issuer,
                    "authorization_endpoint": format!("{issuer}/authorize"),
                    "token_endpoint": format!("{issuer}/token"),
                    "device_authorization_endpoint": format!("{issuer}/device"),
                    "revocation_endpoint": format!("{issuer}/revoke"),
                }),
            ),
            (
                "/device",
                serde_json::json!({
                    "device_code": "d", "user_code": "WDJB-MJHT", "expires_in": 60, "interval": 1,
                    "verification_uri": format!("{issuer}/device"),
                }),
            ),
            (
                "/token",
                serde_json::json!({
                    "access_token": "a", "refresh_token": "r", "id_token": id_token,
                    "token_type": "Bearer", "expires_in": 300,
                }),
            ),
        ] {
            let answer = ResponseTemplate::new(200).set_body_json(answer);
            here.run(Mock::given(path(at)).respond_with(answer).mount(&provider));
        }
        let mut info = info(&[("all", true)], true);
        let offer = info.auth.providers[0].cli.as_mut().unwrap();
        offer.issuer = issuer;
        offer.client_id = "parcel-cli".into();
        offer.revokes_one = false;
        let config = client_config(offer, &settings.server).unwrap();
        let sign_in = || {
            let pending = here.run(begin_device(here.http(), &config)).unwrap();
            here.run(pending.wait()).unwrap()
        };

        drop(sign_in());
        assert_eq!(warnings(), 1, "it would be noticed here");
        give_up(&here, &info, config.issuer(), sign_in());
        assert_eq!(warnings(), 1);
        let asked = here.run(provider.received_requests()).unwrap();
        assert!(asked.iter().all(|r| r.url.path() != "/revoke"));
    }

    #[test]
    fn a_token_is_only_asked_for_the_server_itself() {
        let server = Url::parse("https://parcel.example").unwrap();
        for own in ["https://parcel.example/api", "https://PARCEL.example:443/"] {
            let config = client_config(&cli(Some(own)), &server).unwrap();
            assert_eq!(config.resource(), Some(own));
        }
        for other in [
            "https://parcel.stridelabs.ai/api",
            "http://parcel.example/api",
            "https://parcel.example:8443/api",
            "https://parcel.example.evil.example/api",
            "https://parcel.example@evil.example/api",
            "urn:parcel",
            "parcel",
            "",
        ] {
            let err = client_config(&cli(Some(other)), &server).unwrap_err();
            assert!(
                err.to_string().contains("refusing to sign in"),
                "{other}: {err}"
            );
        }
        // None named: this server's own, whatever path it is under.
        for address in [
            "https://parcel.example",
            "https://parcel.example/under/a/path",
        ] {
            let config = client_config(&cli(None), &Url::parse(address).unwrap()).unwrap();
            assert_eq!(config.resource(), Some("https://parcel.example/api"));
        }
        let odd = CliSignIn {
            issuer: "http://auth.example/\u{1b}[2J".into(),
            ..cli(None)
        };
        let err = client_config(&odd, &server).unwrap_err().to_string();
        assert!(
            err.contains("set up wrong") && !err.contains('\u{1b}'),
            "{err:?}"
        );
    }
}
