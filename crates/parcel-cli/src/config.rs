//! `config.toml`: per-profile server URL.
//!
//! ```toml
//! [profiles.default]
//! server = "https://parcel.stridelabs.ai"
//! ```
//!
//! Sign-ins are beside it, one file per profile and server, in `credentials/`
//! (`sign_in.rs`). Parcel 0.2 and older kept an API token here (`token = …`),
//! which is never used and stays only until the profile signs in anew: until
//! then, going back to the older parcel still works. So the file may hold a
//! secret: it is written atomically (temp file + rename) with mode 0600 inside
//! a 0700 directory, and — like ssh with a private key — a file that other
//! users can read is refused while it holds a token.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use stridelabs_login::cli::LoginFile;
use stridelabs_login::Secret;

use crate::error;

/// Server used when neither `--server`, `PARCEL_SERVER` nor the profile names one.
pub const DEFAULT_SERVER: &str = "https://parcel.stridelabs.ai";
pub const DEFAULT_PROFILE: &str = "default";
const FILE_NAME: &str = "config.toml";
const CREDENTIALS_DIR: &str = "credentials";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFile {
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// An older parcel's API token. Never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("server", &self.server)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl ConfigFile {
    fn has_token(&self) -> bool {
        self.profiles.values().any(|p| p.token.is_some())
    }
}

/// Where the config lives: `PARCEL_CONFIG_DIR`, else `$XDG_CONFIG_HOME/parcel`,
/// else the OS config directory (`~/.config/parcel`,
/// `~/Library/Application Support/parcel`, `%APPDATA%\parcel`).
pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = non_empty_env("PARCEL_CONFIG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(xdg).join("parcel"));
    }
    let base = directories::BaseDirs::new()
        .context("could not determine a config directory; set PARCEL_CONFIG_DIR")?;
    Ok(base.config_dir().join("parcel"))
}

pub fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Reads and writes one `config.toml`.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(dir: &Path) -> Self {
        ConfigStore {
            path: dir.join(FILE_NAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn dir(&self) -> &Path {
        self.path.parent().expect("made by joining a directory")
    }

    /// Load the file; a missing file is an empty config.
    pub fn load(&self) -> Result<ConfigFile> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ConfigFile::default()),
            Err(e) => {
                return Err(e).with_context(|| format!("reading {}", self.path.display()));
            }
        };
        let config: ConfigFile =
            toml::from_str(&text).map_err(|e| parse_error(&self.path, &text, &e))?;
        if config.has_token() {
            check_private(&self.path)?;
        }
        Ok(config)
    }

    /// Write the whole file atomically with mode 0600.
    pub fn save(&self, config: &ConfigFile) -> Result<()> {
        let dir = self.dir();
        create_private_dir(dir)?;
        let text = toml::to_string_pretty(config).context("serializing config")?;
        let tmp = dir.join(format!(".{FILE_NAME}.{}.tmp", std::process::id()));
        // A leftover from a crashed run with the same pid would block create_new.
        let _ = fs::remove_file(&tmp);
        let result = (|| -> Result<()> {
            let mut file = open_private(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &self.path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.with_context(|| format!("writing {}", self.path.display()))
    }
}

#[cfg(unix)]
fn check_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .with_context(|| format!("reading {}", path.display()))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        bail!(
            "{} holds an API token but is accessible by other users (mode {:o}); \
             run `chmod 600 {}`",
            path.display(),
            mode & 0o777,
            path.display()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
}

#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Parse and normalize a server URL: http(s) only, no query or fragment, no
/// trailing slash. A path prefix (`https://host/parcel`) is kept. One with a
/// name or password is refused, unquoted: the address is shown in many places.
pub fn parse_server(input: &str) -> Result<Url> {
    let trimmed = input.trim();
    let mut url = Url::parse(trimmed).map_err(|e| {
        error::usage(format!(
            "invalid server URL: {e} (expected e.g. {DEFAULT_SERVER})"
        ))
    })?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(error::usage(
            "invalid server URL: it must not contain a user name or password",
        ));
    }
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(error::usage(format!(
            "invalid server URL {trimmed:?}: must be an http:// or https:// URL"
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(error::usage(format!(
            "invalid server URL {trimmed:?}: must not have a query or fragment"
        )));
    }
    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(&path);
    Ok(url)
}

/// A word of a command that people are told to run, and paste into a shell.
pub fn shell_quoted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || ":/.-_~%".contains(c);
    if word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The display/storage form of a normalized server URL (no trailing slash).
pub fn server_string(url: &Url) -> String {
    url.as_str().trim_end_matches('/').to_string()
}

pub fn validate_profile_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(error::usage(format!(
            "invalid profile name {name:?}: use letters, digits, '-' or '_'"
        )))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSource {
    /// `--server` or `PARCEL_SERVER`.
    Flag,
    Profile,
    Default,
}

/// The effective server and profile for one invocation. What a request is
/// signed in with is `Credential::of`'s to decide.
#[derive(Debug)]
pub struct Settings {
    pub profile: String,
    pub server: Url,
    pub server_source: ServerSource,
    /// `PARCEL_TOKEN`: used as it is, before any sign-in.
    pub env_token: Option<Secret>,
    pub store: ConfigStore,
    pub config: ConfigFile,
}

impl Settings {
    /// Resolve settings. Precedence for the server: `--server`/`PARCEL_SERVER`
    /// > profile > default.
    pub fn resolve(
        flag_server: Option<&str>,
        profile: &str,
        env_token: Option<String>,
        store: ConfigStore,
    ) -> Result<Self> {
        validate_profile_name(profile)?;
        let config = store.load()?;
        let stored = config.profiles.get(profile);

        let (server, server_source) = match flag_server.filter(|s| !s.trim().is_empty()) {
            Some(s) => (parse_server(s)?, ServerSource::Flag),
            None => match stored.and_then(|p| p.server.as_deref()) {
                Some(s) => (
                    parse_server(s).with_context(|| {
                        format!("profile {profile:?} in {}", store.path().display())
                    })?,
                    ServerSource::Profile,
                ),
                None => (parse_server(DEFAULT_SERVER)?, ServerSource::Default),
            },
        };

        Ok(Settings {
            profile: profile.to_string(),
            server,
            server_source,
            env_token: env_token
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .map(Secret::new),
            store,
            config,
        })
    }

    pub fn server_display(&self) -> String {
        server_string(&self.server)
    }

    /// Where this profile's sign-in at the server in effect is kept. The
    /// server is part of the name, so a sign-in is never sent to another one.
    pub fn login_file(&self) -> LoginFile {
        self.login_file_at(&self.server_display())
    }

    /// Neither a profile's name nor a server's address has a space in it.
    fn login_file_at(&self, server: &str) -> LoginFile {
        LoginFile::new(
            self.store.dir().join(CREDENTIALS_DIR),
            format!("{} {server}", self.profile),
        )
    }

    /// Whether this profile has a sign-in at the server in effect, usable or not.
    pub fn has_login(&self) -> bool {
        self.has_login_at(&self.server_display())
    }

    pub fn has_login_at(&self, server: &str) -> bool {
        self.login_file_at(server).path().exists()
    }

    /// The profile's own server, whatever a flag chose.
    fn own_server(&self) -> Option<Url> {
        let own = self.profile_entry().server;
        parse_server(own.as_deref().unwrap_or(DEFAULT_SERVER)).ok()
    }

    /// The profile's own server, when a flag chose another one and the profile
    /// is logged in there.
    pub fn logged_in_elsewhere(&self) -> Option<String> {
        let own = server_string(&self.own_server()?);
        (own != self.server_display() && self.has_login_at(&own)).then_some(own)
    }

    /// Whether an older parcel left an API token for the server in effect.
    pub fn has_old_token(&self) -> bool {
        self.profile_entry().token.is_some()
            && self.own_server().is_some_and(|own| own == self.server)
    }

    /// What to run to sign in with this profile at the server in effect, which
    /// is named when it isn't the one a plain `parcel login` would take.
    pub fn login_command(&self) -> String {
        if self.own_server().as_ref() == Some(&self.server) {
            self.login_command_anywhere()
        } else {
            self.login_command_here()
        }
    }

    /// [`Settings::login_command`], always with the server: `PARCEL_SERVER`
    /// may be set, and a plain `parcel login` goes by it.
    pub fn login_command_here(&self) -> String {
        // A path may hold `&`.
        let server = shell_quoted(&self.server_display());
        format!("{} --server {server}", self.login_command_anywhere())
    }

    fn login_command_anywhere(&self) -> String {
        if self.profile == DEFAULT_PROFILE {
            "parcel login".into()
        } else {
            format!("parcel login --profile {}", self.profile)
        }
    }

    /// An exit-3 error that says how to log in.
    pub fn not_logged_in(&self) -> anyhow::Error {
        let mut message = format!("not logged in to {}", self.server_display());
        if self.has_old_token() {
            message.push_str(" (the API token saved by an older parcel is no longer used)");
        } else if let Some(other) = self.logged_in_elsewhere() {
            message.push_str(&format!(
                " (profile {:?} is logged in to {other})",
                self.profile
            ));
        }
        error::auth(format!("{message}; run `{}`", self.login_command()))
    }

    pub fn profile_entry(&self) -> Profile {
        self.config
            .profiles
            .get(&self.profile)
            .cloned()
            .unwrap_or_default()
    }

    /// Change this profile's entry in the file as it is now: a login waits for
    /// a person, and another command may have changed the file meanwhile.
    pub fn update_profile(&mut self, change: impl FnOnce(&mut Profile)) -> Result<()> {
        self.config = self.store.load()?;
        let mut entry = self.profile_entry();
        change(&mut entry);
        if entry == Profile::default() {
            self.config.profiles.remove(&self.profile);
        } else {
            self.config.profiles.insert(self.profile.clone(), entry);
        }
        self.store.save(&self.config)
    }
}

/// A TOML error for `config.toml` that never echoes the file's contents.
///
/// `toml::de::Error`'s Display quotes the offending source line, and this
/// file holds API tokens — a stray comma after `token = "pcl_…"` would
/// otherwise print the secret into a terminal, CI log or agent transcript.
/// Only the line number and the parser's message (with anything token-shaped
/// masked) are reported.
fn parse_error(path: &Path, text: &str, e: &toml::de::Error) -> anyhow::Error {
    let line = e
        .span()
        .map(|span| text[..span.start.min(text.len())].matches('\n').count() + 1);
    let location = line.map(|l| format!(" (line {l})")).unwrap_or_default();
    anyhow::anyhow!(
        "{} is not valid TOML{location}: {}",
        path.display(),
        mask_tokens(e.message())
    )
}

fn mask_tokens(message: &str) -> String {
    message
        .split_inclusive(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|word| {
            let trimmed = word.trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
            if trimmed.starts_with("pcl_") {
                word.replacen(trimmed, "pcl_<redacted>", 1)
            } else {
                word.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_errors_never_echo_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text =
            "[profiles.default]\nserver = \"https://x\"\ntoken = \"pcl_supersecretvalue123\",\n";
        std::fs::write(&path, text).unwrap();
        let err = super::parse_error(
            &path,
            text,
            &toml::from_str::<toml::Table>(text).unwrap_err(),
        );
        let shown = format!("{err:#}");
        assert!(!shown.contains("supersecret"), "{shown}");
        assert!(shown.contains("line 3"), "{shown}");
        assert_eq!(
            super::mask_tokens("bad pcl_abc123, ok"),
            "bad pcl_<redacted>, ok"
        );
    }

    use super::*;

    fn store() -> (tempfile::TempDir, ConfigStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(&dir.path().join("nested"));
        (dir, store)
    }

    fn sample() -> ConfigFile {
        let mut config = ConfigFile::default();
        config.profiles.insert(
            "default".into(),
            Profile {
                server: Some("http://localhost:8106".into()),
                token: Some("pcl_secret".into()),
            },
        );
        config.profiles.insert(
            "staging".into(),
            Profile {
                server: Some("https://parcel-staging.stridelabs.ai".into()),
                token: None,
            },
        );
        config
    }

    #[test]
    fn round_trips_and_writes_private_files() {
        let (_dir, store) = store();
        assert_eq!(store.load().unwrap(), ConfigFile::default());
        store.save(&sample()).unwrap();
        assert_eq!(store.load().unwrap(), sample());

        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("[profiles.default]"), "{text}");
        assert!(
            text.contains("server = \"http://localhost:8106\""),
            "{text}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            let dir_mode = fs::metadata(store.path().parent().unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(dir_mode & 0o777, 0o700);
        }
        // No temp files left behind.
        let leftovers: Vec<_> = fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("config.toml")]);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_readable_token_file() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, store) = store();
        store.save(&sample()).unwrap();
        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
        let err = store.load().unwrap_err().to_string();
        assert!(err.contains("accessible by other users"), "{err}");
        assert!(err.contains("chmod 600"), "{err}");

        // Without a token there is nothing to protect.
        let mut no_token = sample();
        no_token.profiles.get_mut("default").unwrap().token = None;
        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o600)).unwrap();
        store.save(&no_token).unwrap();
        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(store.load().unwrap(), no_token);
    }

    #[test]
    fn normalizes_server_urls() {
        let url = parse_server(" https://Parcel.Example.com/ ").unwrap();
        assert_eq!(server_string(&url), "https://parcel.example.com");
        let url = parse_server("http://localhost:8106/prefix/").unwrap();
        assert_eq!(server_string(&url), "http://localhost:8106/prefix");
        assert!(parse_server("ftp://x").is_err());
        assert!(parse_server("parcel.stridelabs.ai").is_err());
        assert!(parse_server("https://x/?a=b").is_err());
        for secret in [
            "https://ann:hunter2@x",
            "https://hunter2@x",
            "https://:hunter2@x",
            "ftp://ann:hunter2@x",
        ] {
            let err = parse_server(secret).unwrap_err().to_string();
            assert!(
                err.contains("password") && !err.contains("hunter2"),
                "{err}"
            );
        }
        let err = parse_server("https://ann:hunter2@x:bad").unwrap_err();
        assert!(!format!("{err:#}").contains("hunter2"), "{err:#}");
    }

    #[test]
    fn resolves_the_server_and_what_it_is_signed_in_with() {
        let (_dir, store) = store();
        store.save(&sample()).unwrap();
        let resolve = |server: Option<&str>, profile: &str, token: Option<&str>| {
            Settings::resolve(server, profile, token.map(String::from), store.clone())
        };

        let s = resolve(None, "default", None).unwrap();
        assert_eq!(s.server_display(), "http://localhost:8106");
        assert_eq!(s.server_source, ServerSource::Profile);
        assert!(s.has_old_token() && s.env_token.is_none());
        let err = s.not_logged_in();
        assert_eq!(error::exit_code(&err), error::EXIT_AUTH);
        assert_eq!(
            err.to_string(),
            "not logged in to http://localhost:8106 (the API token saved by an older parcel is \
             no longer used); run `parcel login`"
        );

        // The same server via the flag (trailing slash ignored) has the same file.
        let same = resolve(Some("http://localhost:8106/"), "default", None).unwrap();
        assert_eq!(same.login_file().path(), s.login_file().path());
        // Another server, or another profile, has its own.
        let other = resolve(Some("https://evil.example"), "default", None).unwrap();
        let staging = resolve(Some("http://localhost:8106"), "staging", None).unwrap();
        for one in [&other, &staging] {
            assert_ne!(one.login_file().path(), s.login_file().path());
            assert!(!one.has_old_token());
        }
        assert_eq!(other.logged_in_elsewhere(), None);
        fs::create_dir_all(s.login_file().path().parent().unwrap()).unwrap();
        fs::write(s.login_file().path(), "").unwrap();
        let err = other.not_logged_in().to_string();
        assert!(
            err.contains("is logged in to http://localhost:8106"),
            "{err}"
        );
        // Following the advice has to sign in where the command failed.
        assert!(
            err.ends_with("run `parcel login --server https://evil.example`"),
            "{err}"
        );
        let odd = resolve(Some("https://evil.example/a&b'c"), "default", None).unwrap();
        assert_eq!(
            odd.login_command(),
            r"parcel login --server 'https://evil.example/a&b'\''c'"
        );
        // zsh takes brackets for a pattern.
        let v6 = resolve(Some("http://[::1]:8106"), "default", None).unwrap();
        assert_eq!(
            v6.login_command(),
            "parcel login --server 'http://[::1]:8106'"
        );
        let err = resolve(Some("https://evil.example"), "fresh", None)
            .unwrap()
            .not_logged_in()
            .to_string();
        assert!(
            err.ends_with("run `parcel login --profile fresh --server https://evil.example`"),
            "{err}"
        );

        let s = resolve(None, "default", Some(" at-env \n")).unwrap();
        assert_eq!(s.env_token.as_ref().unwrap().expose(), "at-env");
        let shown = format!("{s:?}");
        assert!(
            !shown.contains("at-env") && !shown.contains("pcl_secret"),
            "{shown}"
        );
        assert!(resolve(None, "default", Some("  "))
            .unwrap()
            .env_token
            .is_none());

        // A profile without a server uses the default.
        let s = resolve(None, "fresh", None).unwrap();
        assert_eq!(s.server_display(), DEFAULT_SERVER);
        assert_eq!(s.server_source, ServerSource::Default);
        let err = s.not_logged_in().to_string();
        assert!(err.ends_with("run `parcel login --profile fresh`"), "{err}");

        assert!(resolve(None, "bad name", None).is_err());
    }

    #[test]
    fn a_profile_changes_in_the_file_as_it_is_now() {
        let (_dir, store) = store();
        store.save(&sample()).unwrap();
        let mut waiting = Settings::resolve(None, "default", None, store.clone()).unwrap();
        let mut other = Settings::resolve(None, "staging", None, store.clone()).unwrap();
        other
            .update_profile(|p| p.server = Some("https://changed.example".into()))
            .unwrap();
        waiting.update_profile(|p| p.token = None).unwrap();
        let now = store.load().unwrap();
        assert_eq!(now.profiles["default"].token, None);
        assert_eq!(
            now.profiles["staging"].server.as_deref(),
            Some("https://changed.example")
        );
    }

    /// The token is judged by the server it is saved with now, not by the one
    /// this command read when it started.
    #[test]
    fn set_server_drops_a_token_that_came_from_another_server_meanwhile() {
        let (_dir, store) = store();
        store.save(&sample()).unwrap();
        let begun = Settings::resolve(None, "default", None, store.clone()).unwrap();
        let mut other = Settings::resolve(None, "default", None, store.clone()).unwrap();
        other
            .update_profile(|p| p.server = Some("https://changed.example".into()))
            .unwrap();
        let url = begun.server_display();
        crate::commands::local::config(begun, crate::cli::ConfigCommand::SetServer { url })
            .unwrap();
        let now = store.load().unwrap();
        assert_eq!(
            now.profiles["default"].server.as_deref(),
            Some("http://localhost:8106")
        );
        assert_eq!(now.profiles["default"].token, None);
    }

    /// Going back to an older parcel needs it.
    #[test]
    fn set_server_keeps_a_token_of_the_same_server() {
        let (_dir, store) = store();
        let mut config = sample();
        let saved = config.profiles.get_mut("default").unwrap();
        saved.server = Some("http://localhost:8106/".into());
        let token = saved.token.clone();
        assert!(token.is_some());
        store.save(&config).unwrap();
        let settings = Settings::resolve(None, "default", None, store.clone()).unwrap();
        let url = "http://localhost:8106".to_string();
        crate::commands::local::config(settings, crate::cli::ConfigCommand::SetServer { url })
            .unwrap();
        assert_eq!(store.load().unwrap().profiles["default"].token, token);
    }
}
