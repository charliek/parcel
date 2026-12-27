//! Signing in, and what every request is signed in with: the built `parcel`
//! binary against a stand-in provider and server (`common/provider.rs`). The
//! same against the real server and a strict provider is in
//! `tests/functional/test_sign_in.py`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use common::provider::{bearer, person, Provider, EMAIL};
use common::terminal::Terminal;
use common::*;

mod common;

const OLD_TOKEN: &str = "pcl_from_an_older_parcel";
const QUESTION: &str = "Use this account at";

/// `parcel` where a person could see a browser, with the stand-in openers.
fn at_the_desk(sandbox: &Sandbox, server: &str) -> Command {
    let mut cmd = sandbox.parcel(server);
    cmd.env("PATH", no_browser(sandbox)).env("DISPLAY", ":0");
    cmd
}

/// A login without a terminal, by pasting.
fn unattended(sandbox: &Sandbox, server: &str) -> Command {
    let mut cmd = sandbox.parcel(server);
    cmd.args(["login", "--no-browser", "--yes"]);
    cmd
}

/// The short way to a stored sign-in.
#[track_caller]
fn log_in(provider: &Provider, sandbox: &Sandbox, more: &[&str]) {
    let mut cmd = unattended(sandbox, &provider.parcel().uri());
    let out = pasting(provider, cmd.args(more), |address| vec![address]);
    assert_code(&out, 0);
}

/// Run a login that asks for an address, and answer with the lines `paste`
/// makes of the right one.
fn pasting(
    provider: &Provider,
    cmd: &mut Command,
    paste: impl FnOnce(String) -> Vec<String>,
) -> Output {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut from = BufReader::new(child.stderr.take().unwrap());
    let mut said = String::new();
    let authorize = loop {
        let mut line = String::new();
        if from.read_line(&mut line).unwrap() == 0 {
            break None;
        }
        said.push_str(&line);
        if line.contains("/authorize?") {
            break Some(line.trim().to_string());
        }
    };
    let mut keyboard = child.stdin.take().unwrap();
    if let Some(authorize) = authorize {
        for line in paste(provider.browse(&authorize)) {
            writeln!(keyboard, "{line}").unwrap();
        }
    }
    drop(keyboard);
    from.read_to_string(&mut said).unwrap();
    let mut out = child.wait_with_output().unwrap();
    out.stderr = said.into_bytes();
    out
}

#[track_caller]
fn wait_a_while(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("still waiting for something");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The exit code and stderr of a command whose stdin says nothing and stays
/// open, as an agent's may.
#[track_caller]
fn finish_with_open_input(cmd: &mut Command) -> (Option<i32>, String) {
    use std::io::Read;
    let cmd = cmd.stdin(Stdio::piped()).stdout(Stdio::null());
    let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
    let input = child.stdin.take().unwrap();
    let status = wait_a_while(&mut child);
    drop(input);
    let mut said = String::new();
    let mut from = child.stderr.take().unwrap();
    from.read_to_string(&mut said).unwrap();
    (status.code(), said)
}

fn credentials(sandbox: &Sandbox) -> Vec<PathBuf> {
    let dir = fs::read_dir(sandbox.config_dir().join("credentials"));
    let files = dir.into_iter().flatten().map(|e| e.unwrap().path());
    files
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect()
}

/// The file of the one login there is.
#[track_caller]
fn the_login(sandbox: &Sandbox) -> PathBuf {
    let [file] = &credentials(sandbox)[..] else {
        panic!("one login")
    };
    file.clone()
}

/// A field of the one login there is.
#[track_caller]
fn stored(sandbox: &Sandbox, field: &str) -> String {
    let login: Value = serde_json::from_slice(&fs::read(the_login(sandbox)).unwrap()).unwrap();
    login[field].as_str().unwrap().to_string()
}

fn mode(path: PathBuf) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Wait for the address the stand-in browser was asked to open.
#[track_caller]
fn wait_for_the_browser(sandbox: &Sandbox) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let [address] = &opened(sandbox)[..] {
            return address.clone();
        }
        assert!(Instant::now() < deadline, "no browser was opened");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A login that asks for an address to be pasted, which nobody does.
#[track_caller]
fn stops_at_the_address(cmd: &mut Command) {
    let login = Terminal::run(cmd);
    login.wait_for("Address: ");
    login.interrupt();
    login.finish();
}

/// Every request the server got, but for `/info`: its path and bearer token.
async fn asked_of_parcel(provider: &Provider) -> Vec<(String, Option<String>)> {
    let requests = provider.parcel().received_requests().await.unwrap();
    let others = requests.iter().filter(|r| r.url.path() != "/api/v1/info");
    others
        .map(|r| (r.url.path().to_string(), bearer(r)))
        .collect()
}

// ---------------------------------------------------------------- signing in

#[tokio::test]
async fn the_browser_way_stores_nothing_before_the_answer() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    sandbox.save_old_token(&server, OLD_TOKEN);

    let mut login = Terminal::run(at_the_desk(&sandbox, &server).arg("login"));
    let back = provider.browse(&wait_for_the_browser(&sandbox));
    let page = reqwest::get(back).await.unwrap().text().await.unwrap();
    assert!(page.contains("Parcel"), "{page}");

    let screen = login.wait_for(QUESTION);
    // The address too, for a browser that was started and shows nothing.
    let asked = opened(&sandbox).remove(0);
    let shown = format!("\n  {asked}\n\nWaiting for you to sign in");
    assert!(screen.contains(&shown), "{screen}");
    assert!(!screen.contains("note: "), "{screen}");
    let question = format!("as Ada <{EMAIL}>. {QUESTION} {server}? [y/N]");
    assert!(screen.contains(&question), "{screen}");
    // The server hasn't been asked, and nothing has changed here.
    assert_eq!(asked_of_parcel(&provider).await, []);
    assert!(credentials(&sandbox).is_empty());
    assert!(fs::read_to_string(sandbox.config_path())
        .unwrap()
        .contains(OLD_TOKEN));

    login.type_line("y");
    let (code, screen) = login.finish();
    assert_eq!(code, Some(0), "{screen}");
    assert!(
        screen.ends_with(&format!("Logged in to {server} as {EMAIL}\n")),
        "{screen}"
    );
    provider.assert_silent(&screen);

    assert_eq!(mode(the_login(&sandbox)), 0o600);
    assert_eq!(mode(sandbox.config_dir().join("credentials")), 0o700);
    let config = fs::read_to_string(sandbox.config_path()).unwrap();
    assert!(
        !config.contains("token") && config.contains(&server),
        "{config}"
    );

    // `max_age`, and the server's own address for `resource`.
    let asked = opened(&sandbox).remove(0);
    assert!(asked.contains("max_age=900"), "{asked}");
    let resource = reqwest::Url::parse(&asked).unwrap();
    let resource = resource
        .query_pairs()
        .find(|(k, _)| k == "resource")
        .unwrap()
        .1
        .into_owned();
    assert_eq!(resource, format!("{server}/api"));

    let out = run(sandbox.parcel(&server).arg("whoami"));
    assert_code(&out, 0);
    assert!(stdout(&out).starts_with(&format!("Ada <{EMAIL}>\n")));
}

/// The opener is watched for a moment, and the address is there before that. If
/// it fails, nothing listens at that address any more, and a code takes over.
#[tokio::test]
async fn the_address_is_shown_before_a_browser_fails_to_open() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    provider.state().offers_codes = true;
    // No opener at all. One that fails would have to do so within that moment,
    // and one that can't be run is passed over for the system's own.
    let nothing = sandbox.root.join("nothing");
    fs::create_dir(&nothing).unwrap();
    let mut cmd = at_the_desk(&sandbox, &server);
    let mut login = Terminal::run(cmd.env("PATH", nothing).arg("login"));
    let screen = login.wait_for(QUESTION);
    let at = |text: &str| {
        let found = screen.find(text);
        found.unwrap_or_else(|| panic!("no {text:?} on:\n{screen}"))
    };
    let address = at(&format!("\n  {}/authorize?", provider.state().issuer));
    let note = at("note: could not open the browser: ");
    let code = at("WDJB-MJHT");
    assert!(address < note && note < code, "{screen}");
    assert!(
        screen[note..code].contains("the address above no longer works\n"),
        "{screen}"
    );
    assert!(
        !screen[..note].contains("Waiting for you to sign in"),
        "{screen}"
    );
    login.type_line("y");
    assert_eq!(login.finish().0, Some(0));
}

/// Without a terminal, over SSH, or with nowhere to show one, no browser is
/// opened, whatever the flags; without a named way and `--yes`, nothing starts.
#[tokio::test]
async fn a_browser_is_opened_only_where_a_person_sees_it() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    for flags in [&[][..], &["--yes"], &["--no-browser"], &["--device"]] {
        let out = run(at_the_desk(&sandbox, &server).arg("login").args(flags));
        assert_code(&out, 3);
        assert!(
            stderr(&out).contains("no terminal here"),
            "{}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), "");
    }
    assert_eq!(provider.state().asked, [""; 0], "nothing was started");

    let over_ssh = [
        ("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22"),
        ("SSH_TTY", "/dev/pts/1"),
    ];
    for ssh in over_ssh {
        let mut login = at_the_desk(&sandbox, &server);
        stops_at_the_address(login.env(ssh.0, ssh.1).arg("login"));
    }
    let mut named = Terminal::run(at_the_desk(&sandbox, &server).args(["login", "--no-browser"]));
    named.wait_for("Address: ");
    // Ctrl-D: no address is coming.
    named.type_line("\u{4}");
    let (code, screen) = named.finish();
    assert_eq!(code, Some(3), "{screen}");
    assert!(screen.contains("no address was pasted"), "{screen}");
    if cfg!(target_os = "linux") {
        let mut login = at_the_desk(&sandbox, &server);
        stops_at_the_address(login.env_remove("DISPLAY").arg("login"));
    }
    assert_eq!(opened(&sandbox), [""; 0]);
    assert!(credentials(&sandbox).is_empty());

    // The control: at the desk, the same stand-in is opened. All that a person
    // reads is on stderr, so stdout may go to a file.
    let file = fs::File::create(sandbox.root.join("out")).unwrap();
    let mut login = at_the_desk(&sandbox, &server);
    let login = Terminal::run_with_stdout(login.arg("login"), file);
    wait_for_the_browser(&sandbox);
    login.interrupt();
    login.finish();
}

#[tokio::test]
async fn pasting_asks_again_after_a_wrong_address() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let mut cmd = unattended(&sandbox, &server);
    let out = pasting(&provider, &mut cmd, |address| {
        let other = address.replace("state=", "state=x");
        vec!["what?".into(), String::new(), other, address]
    });
    assert_code(&out, 0);
    assert_eq!(stdout(&out), format!("Logged in to {server} as {EMAIL}\n"));
    let said = stderr(&out);
    assert!(
        said.contains("not the address the browser was sent to"),
        "{said}"
    );
    assert!(said.contains("belongs to another sign-in"), "{said}");
    assert!(said.contains(&format!("as Ada <{EMAIL}>")), "{said}");
    provider.assert_silent(&said);

    // Input that ends without one: exit 3, and what was there stays.
    let out = pasting(&provider, cmd.args(["--profile", "other"]), |_| vec![]);
    assert_code(&out, 3);
    assert!(
        stderr(&out).contains("no address was pasted"),
        "{}",
        stderr(&out)
    );
    assert_eq!(credentials(&sandbox).len(), 1);
}

#[tokio::test]
async fn a_code_is_shown_where_the_provider_has_them() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    provider.state().offers_codes = true;
    let out = run(sandbox.parcel(&server).args(["login", "--device", "--yes"]));
    assert_code(&out, 0);
    let said = stderr(&out);
    let shown = format!("{}/device\n  WDJB-MJHT\n", provider.state().issuer);
    assert!(said.contains(&shown), "{said}");
    assert!(
        said.contains("The code is good for less than a minute."),
        "{said}"
    );
    provider.assert_silent(&(said + &stdout(&out)));

    // Over SSH nobody has to name it.
    let mut login = at_the_desk(&sandbox, &server);
    let mut login = Terminal::run(login.env("SSH_CONNECTION", "a 1 b 2").arg("login"));
    login.wait_for("WDJB-MJHT");
    login.wait_for(QUESTION);
    login.type_line("yes");
    assert_eq!(login.finish().0, Some(0));
    assert_eq!(opened(&sandbox), [""; 0]);

    // A provider that has none, and one that has them for other clients: at a
    // terminal an address to paste, and a line that says why. Without one nobody
    // can paste, and the command ends though its input stays open.
    for (offers, refuses, why) in [
        (false, false, "does not offer signing in with a code"),
        (true, true, "this client may not sign in with a code"),
    ] {
        provider.state().offers_codes = offers;
        provider.state().refuses_codes = refuses;
        let args = ["login", "--device", "--yes"];
        let mut login = Terminal::run(at_the_desk(&sandbox, &server).args(args));
        let screen = login.wait_for("Address: ");
        assert!(screen.contains(why), "{screen}");
        let authorize = screen.lines().find(|l| l.contains("/authorize?")).unwrap();
        login.type_line(&provider.browse(authorize.trim()));
        let (code, screen) = login.finish();
        assert_eq!(code, Some(0), "{screen}");

        let mut agent = sandbox.parcel(&server);
        let (code, said) = finish_with_open_input(agent.args(args));
        assert_eq!(code, Some(3), "{said}");
        let help = "run `parcel login --no-browser` in a terminal";
        assert!(said.contains(why) && said.contains(help), "{said}");
        assert!(!said.contains("/authorize?"), "{said}");
        // One of several has to be named again.
        let (_, said) = finish_with_open_input(agent.args(["--provider", "test"]));
        let help = "run `parcel login --provider test --no-browser` in a terminal";
        assert!(said.contains(help), "{said}");
    }
}

/// A server can say anything of itself. It gets no sign-in meant for another.
#[tokio::test]
async fn a_server_that_asks_for_anothers_sign_in_gets_none() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let mut info = provider.info();
    info["auth"]["providers"][0]["cli"]["resource"] = json!("https://parcel.stridelabs.ai/api");
    provider.say(info).await;
    for flags in [&[][..], &["--device"], &["--no-browser"]] {
        let login = Terminal::run(at_the_desk(&sandbox, &server).arg("login").args(flags));
        let (code, screen) = login.finish();
        assert_eq!(code, Some(1), "{screen}");
        assert!(screen.contains("refusing to sign in"), "{screen}");
        assert!(
            screen.contains("https://parcel.stridelabs.ai/api"),
            "{screen}"
        );
    }
    assert_eq!(provider.state().asked, [""; 0], "nothing was started");
    assert_eq!(opened(&sandbox), [""; 0]);
}

/// It may leave out whom a sign-in is for. slauth gives a token for the real
/// Parcel then, so the command names the server itself, and a provider that
/// doesn't know it gives nothing. That is the end: no second try without.
#[tokio::test]
async fn a_server_that_names_no_resource_gets_no_other_servers_token() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let mut info = provider.info();
    let cli = info["auth"]["providers"][0]["cli"].as_object_mut().unwrap();
    cli.remove("resource");
    provider.say(info).await;
    provider.state().knows_resource = false;
    provider.state().offers_codes = true;
    for way in ["--no-browser", "--device"] {
        let mut cmd = sandbox.parcel(&server);
        let out = pasting(&provider, cmd.args(["login", way, "--yes"]), |a| vec![a]);
        assert_code(&out, 1);
        let said = stderr(&out);
        let why = format!(
            "refused a sign-in for {server}/api (invalid_target): this server's resource isn't \
             registered there"
        );
        assert!(said.contains(&why), "{said}");
    }
    assert_eq!(asked_of_parcel(&provider).await, []);
    assert_eq!(provider.state().secrets, [""; 0], "nothing was issued");
    assert_eq!(provider.state().asked, ["discovery", "discovery", "device"]);

    // One that knows it, or takes no notice of the parameter.
    provider.state().knows_resource = true;
    log_in(&provider, &sandbox, &[]);
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

#[tokio::test]
async fn servers_that_have_no_sign_in_say_so() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let mut info = provider.info();
    info["auth"]["mode"] = json!("dev");
    provider.say(info).await;
    let out = run(&mut unattended(&sandbox, &server));
    assert_code(&out, 0);
    assert!(
        stdout(&out).contains("no login is needed"),
        "{}",
        stdout(&out)
    );
    assert!(stdout(&out).contains("PARCEL_TOKEN"), "{}", stdout(&out));

    let provider = Provider::start().await;
    let server = provider.parcel().uri();
    let mut info = provider.info();
    info["features"] = json!(["tags"]);
    provider.say(info).await;
    let out = run(&mut unattended(&sandbox, &server));
    assert_code(&out, 1);
    assert!(
        stderr(&out).contains("too old for this parcel"),
        "{}",
        stderr(&out)
    );

    let provider = Provider::start().await;
    let server = provider.parcel().uri();
    let mut info = provider.info();
    info["auth"]["providers"][0]["cli"] = Value::Null;
    provider.say(info).await;
    let out = run(&mut unattended(&sandbox, &server));
    assert_code(&out, 1);
    assert_eq!(
        stderr(&out),
        "error: this server doesn't offer command-line sign-in\n"
    );
    assert_eq!(provider.state().asked, [""; 0]);
}

/// Ctrl-C ends a login wherever it is, as a "no" does, and leaves no sign-in at
/// the provider.
#[tokio::test]
async fn ctrl_c_is_a_no_wherever_a_login_waits() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let me = Mock::given(method("GET")).and(path("/api/v1/me"));
    let late = ResponseTemplate::new(200).set_delay(Duration::from_secs(60));
    let me = me.respond_with(late).with_priority(1);
    me.mount(provider.parcel()).await;
    let ends_in_a_no = |login: Terminal| {
        login.interrupt();
        let (code, screen) = login.finish();
        assert_eq!(code, Some(3), "{screen}");
        assert!(screen.contains("the login was cancelled"), "{screen}");
        assert!(!screen.contains("note: the new"), "{screen}");
    };
    let pasted = |more: &[&str]| {
        let mut cmd = sandbox.parcel(&server);
        let mut login = Terminal::run(cmd.args(["login", "--no-browser"]).args(more));
        let screen = login.wait_for("Address: ");
        let authorize = screen.lines().find(|l| l.contains("/authorize?")).unwrap();
        login.type_line(&provider.browse(authorize.trim()));
        login
    };
    let to_the_question = || {
        let login = pasted(&[]);
        login.wait_for(QUESTION);
        login
    };

    ends_in_a_no(to_the_question());
    assert_eq!(provider.state().revoked.len(), 1);
    assert_eq!(asked_of_parcel(&provider).await, []);

    // While the server is asked whether it takes this person.
    let mut login = to_the_question();
    login.type_line("y");
    let deadline = Instant::now() + Duration::from_secs(20);
    while asked_of_parcel(&provider).await.is_empty() {
        assert!(Instant::now() < deadline, "{}", login.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    ends_in_a_no(login);
    assert_eq!(provider.state().revoked.len(), 2);

    // While the code is exchanged, which is heard out: nobody is asked after that.
    provider.state().token_delay = Duration::from_secs(1);
    provider.state().asked.clear();
    let login = pasted(&["--yes"]);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !provider
        .state()
        .asked
        .iter()
        .any(|a| a.starts_with("token"))
    {
        assert!(Instant::now() < deadline, "{}", login.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    ends_in_a_no(login);
    assert_eq!(provider.state().revoked.len(), 3);
    assert_eq!(asked_of_parcel(&provider).await.len(), 1);

    // A provider that refuses the code only when it is waited for: the login
    // goes on to pasting, and has listened for Ctrl-C by then.
    provider.state().offers_codes = true;
    provider.state().token_answer = Some((400, json!({"error": "unauthorized_client"})));
    let login = Terminal::run(sandbox.parcel(&server).args(["login", "--device"]));
    login.wait_for("Address: ");
    ends_in_a_no(login);
    assert!(credentials(&sandbox).is_empty());
}

/// A script's `parcel login … &` is started with the key ignored: a Ctrl-C there
/// is meant for the script.
#[tokio::test]
async fn ctrl_c_that_was_ignored_stays_ignored() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let mut cmd = sandbox.parcel(&provider.parcel().uri());
    cmd.args(["login", "--no-browser"]);
    let mut deaf = Command::new("sh");
    deaf.args(["-c", "trap '' INT; exec \"$0\" \"$@\""]);
    deaf.arg(cmd.get_program()).args(cmd.get_args());
    for (name, value) in cmd.get_envs() {
        match value {
            Some(value) => deaf.env(name, value),
            None => deaf.env_remove(name),
        };
    }
    let mut login = Terminal::run(&mut deaf);
    let screen = login.wait_for("Address: ");
    login.interrupt();
    let authorize = screen.lines().find(|l| l.contains("/authorize?")).unwrap();
    login.type_line(&provider.browse(authorize.trim()));
    login.wait_for(QUESTION);
    login.interrupt();
    login.type_line("y");
    let (code, screen) = login.finish();
    assert_eq!(code, Some(0), "{screen}");
    assert_eq!(credentials(&sandbox).len(), 1);
}

/// Before a login has begun anything there is nothing to hear out.
#[tokio::test]
async fn ctrl_c_does_not_wait_for_a_slow_provider() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    provider.state().discovery_delay = Duration::from_secs(60);
    for way in ["--no-browser", "--device"] {
        provider.state().asked.clear();
        let mut cmd = sandbox.parcel(&provider.parcel().uri());
        let login = Terminal::run(cmd.args(["login", way]));
        let start = Instant::now();
        while provider.state().asked.is_empty() {
            assert!(start.elapsed().as_secs() < 20, "{}", login.screen());
            std::thread::sleep(Duration::from_millis(20));
        }
        login.interrupt();
        let (code, screen) = login.finish();
        assert_eq!(code, Some(3), "{way}: {screen}");
        assert!(screen.contains("the login was cancelled"), "{screen}");
    }
}

/// The first Ctrl-C is heard out, which can take a while. Another one isn't.
#[tokio::test]
async fn a_second_ctrl_c_ends_the_command() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    provider.state().ending_delay = Duration::from_secs(60);
    let mut cmd = sandbox.parcel(&provider.parcel().uri());
    let mut login = Terminal::run(cmd.args(["login", "--no-browser"]));
    let screen = login.wait_for("Address: ");
    let authorize = screen.lines().find(|l| l.contains("/authorize?")).unwrap();
    login.type_line(&provider.browse(authorize.trim()));
    login.wait_for(QUESTION);
    login.interrupt();
    let first = Instant::now();
    while !provider.state().asked.contains(&"revoke".to_string()) {
        assert!(first.elapsed().as_secs() < 20, "{}", login.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    login.wait_for("Ctrl-C again ends this at once");
    login.interrupt();
    let (code, screen) = login.finish();
    assert_eq!(code, Some(130), "{screen}");
    assert!(credentials(&sandbox).is_empty());
}

/// A provider that let an earlier sign-in of the browser through: the new one is
/// refused before anybody holds it, ended, and told of when it can't be.
#[tokio::test]
async fn a_password_given_too_long_ago_is_no_sign_in() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    provider.state().password_age = 3600;
    for ends in [true, false] {
        provider.state().ends_sign_ins = ends;
        let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
        assert_code(&out, 3);
        let said = stderr(&out);
        assert!(said.contains("given too long ago"), "{said}");
        let told = said.contains("note: the new sign-in could not be ended");
        assert_eq!(told, !ends, "{said}");
        assert_eq!(provider.state().revoked.len(), 1);
    }

    // Where ending one would end others, it isn't asked to.
    let mut info = provider.info();
    info["auth"]["providers"][0]["cli"]["revokes_one"] = json!(false);
    provider.say(info).await;
    provider.state().ends_sign_ins = true;
    provider.state().asked.clear();
    let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
    assert_code(&out, 3);
    let said = stderr(&out);
    assert!(
        said.contains("note: the new sign-in was not ended"),
        "{said}"
    );
    assert!(!provider.state().asked.contains(&"revoke".to_string()));
    assert_eq!(asked_of_parcel(&provider).await, []);
}

/// Whatever stops a login after the provider has said yes, the new sign-in is
/// ended there: nobody holds it any more.
#[tokio::test]
async fn a_sign_in_that_is_not_kept_is_ended() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let not_text = &b"y\xff"[..];
    for (n, answer) in [&b"n"[..], b"", b"\x04", not_text].iter().enumerate() {
        let mut cmd = sandbox.parcel(&server);
        let mut login = Terminal::run(cmd.args(["login", "--no-browser"]));
        let screen = login.wait_for("Address: ");
        let authorize = screen.lines().find(|l| l.contains("/authorize?")).unwrap();
        login.type_line(&provider.browse(authorize.trim()));
        login.wait_for(QUESTION);
        login.type_bytes(answer);
        let (code, screen) = login.finish();
        assert_eq!(code, Some(3), "{answer:?}: {screen}");
        assert!(screen.contains("the login was cancelled"), "{screen}");
        assert_eq!(provider.state().revoked.len(), n + 1, "{answer:?}");
    }
    assert_eq!(asked_of_parcel(&provider).await, []);

    // A server that doesn't take it. Only a 401 is about signing in, and a 404
    // is not the exit 4 of a parcel that doesn't exist.
    for (n, (status, exit)) in [(401, 3), (404, 1), (503, 1)].into_iter().enumerate() {
        provider.state().me_answer = Some((status, error_body("not you", "x")));
        let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
        assert_code(&out, exit);
        let said = stderr(&out);
        assert!(
            said.contains("did not take this sign-in: not you"),
            "{said}"
        );
        assert!(!said.contains("note: "), "{said}");
        assert_eq!(provider.state().revoked.len(), n + 5, "{status}");
    }

    // One that lives on all the same is not kept quiet about: the provider
    // doesn't end it, or could end others with it.
    let issuer = provider.state().issuer.clone();
    for (ends, note) in [
        (false, format!("could not be ended at {issuer} (")),
        (true, format!("was not ended at {issuer}, since")),
    ] {
        provider.state().ends_sign_ins = ends;
        if ends {
            let mut one_of_many = provider.info();
            one_of_many["auth"]["providers"][0]["cli"]["revokes_one"] = json!(false);
            provider.say(one_of_many).await;
        }
        let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
        assert_code(&out, 1);
        let said = stderr(&out);
        let note = format!("\nnote: the new sign-in {note}");
        assert!(said.contains(&note), "{said}");
        assert_eq!(provider.state().revoked.len(), 7, "{said}");
    }
    assert!(credentials(&sandbox).is_empty());
}

/// A relay to `provider` that has forgotten a connection by the time a second
/// request comes on it, as a provider or a proxy does with an idle one. Returns
/// its address.
fn forgetful_relay(provider: &str) -> String {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::AtomicBool;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let provider = provider.strip_prefix("http://").unwrap().to_string();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let (mut client, mut back) = {
                let client = client.unwrap();
                (client.try_clone().unwrap(), client)
            };
            let mut server = TcpStream::connect(&provider).unwrap();
            let mut answers = server.try_clone().unwrap();
            let answered = Arc::new(AtomicBool::new(false));
            let seen = answered.clone();
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = answers.read(&mut buf) {
                    seen.store(true, Ordering::SeqCst);
                    if back.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = client.read(&mut buf) {
                    if answered.load(Ordering::SeqCst) || server.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = client.shutdown(Shutdown::Both);
                let _ = server.shutdown(Shutdown::Both);
            });
        }
    });
    address
}

/// A person takes a while, twice: to bring the address back, and to say whether
/// it is the right account. The provider may have let the connection go.
#[tokio::test]
async fn a_pause_costs_no_sign_in() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let issuer = forgetful_relay(&provider.state().issuer);
    provider.state().issuer = issuer.clone();
    let mut info = provider.info();
    info["auth"]["providers"][0]["cli"]["issuer"] = json!(issuer);
    provider.say(info).await;

    let mut cmd = sandbox.parcel(&provider.parcel().uri());
    let mut login = Terminal::run(cmd.args(["login", "--no-browser"]));
    let screen = login.wait_for("Address: ");
    let authorize = screen.lines().find(|l| l.contains("/authorize?")).unwrap();
    login.type_line(&provider.browse(authorize.trim()));
    login.wait_for(QUESTION);
    login.type_line("n");
    let (code, screen) = login.finish();
    assert_eq!(code, Some(3), "{screen}");
    assert!(!screen.contains("note: "), "{screen}");
    assert_eq!(provider.state().revoked.len(), 1);
}

/// `parcel login --device --yes 2>&1 | head`: whoever read the code may have
/// stopped reading when the sign-in arrives.
#[tokio::test]
async fn a_login_is_kept_when_nobody_reads_any_more() {
    use std::io::{BufRead, BufReader};
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    provider.state().offers_codes = true;
    provider.state().holds_codes = true;
    let mut cmd = sandbox.parcel(&server);
    let cmd = cmd.args(["login", "--device", "--yes"]);
    let cmd = cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap().contains("Waiting for you")));
    drop(lines);
    assert!(credentials(&sandbox).is_empty(), "not signed in yet");
    provider.state().holds_codes = false;
    assert_eq!(wait_a_while(&mut child).code(), Some(0));
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

/// A login that can't be written down is ended, and what was there stays.
#[tokio::test]
async fn a_login_that_cannot_be_stored_changes_nothing() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    sandbox.save_old_token(&server, OLD_TOKEN);
    let file = the_login(&sandbox);
    let before = (
        fs::read(&file).unwrap(),
        fs::read(sandbox.config_path()).unwrap(),
    );
    let dir = sandbox.config_dir().join("credentials");
    let allow = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();

    // Ended; one that the provider doesn't end; one that could take others with
    // it. The one that stays is never touched.
    let issuer = provider.state().issuer.clone();
    let mut one_of_many = provider.info();
    one_of_many["auth"]["providers"][0]["cli"]["revokes_one"] = json!(false);
    for (ends, note) in [
        (true, None),
        (false, Some(format!("could not be ended at {issuer} ("))),
        (true, Some(format!("was not ended at {issuer}, since"))),
    ] {
        provider.state().ends_sign_ins = ends;
        if ends && note.is_some() {
            provider.say(one_of_many.clone()).await;
        }
        allow(0o500);
        let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
        allow(0o700);
        assert_code(&out, 1);
        assert_eq!(stdout(&out), "");
        let said = stderr(&out);
        assert!(said.contains("\nerror: "), "{said}");
        let notes: Vec<_> = said.lines().filter(|l| l.starts_with("note: ")).collect();
        assert_eq!(notes.len(), usize::from(note.is_some()), "{said}");
        if let Some(note) = note {
            let note = format!("note: the new sign-in {note}");
            assert!(notes[0].starts_with(&note), "{said}");
        }
        let after = (
            fs::read(&file).unwrap(),
            fs::read(sandbox.config_path()).unwrap(),
        );
        assert!(before == after, "a file changed");
        let revoked = provider.state().revoked.clone();
        assert_eq!(revoked.len(), 1, "the first new one, and it alone");
        assert!(!String::from_utf8_lossy(&before.0).contains(&revoked[0]));
    }
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

/// Once it is stored, the login is good, whatever becomes of the settings.
#[tokio::test]
async fn a_login_whose_settings_cannot_be_saved_says_that_it_is_one() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let old = stored(&sandbox, "refresh_token");
    let allow = |mode| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(sandbox.config_dir(), mode).unwrap();
    };
    allow(0o500);
    let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
    allow(0o700);
    assert_code(&out, 1);
    let said = stderr(&out);
    let why = format!(
        "\nerror: signed in to {server}, but the settings could not be saved: writing {}",
        sandbox.config_path().display()
    );
    assert!(said.contains(&why), "{said}");
    assert_ne!(stored(&sandbox, "refresh_token"), old);
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

/// The login that is replaced is ended where the server says that this ends no
/// other, whatever it says of its other providers. One from anywhere else is
/// left, and its provider isn't even asked.
#[tokio::test]
async fn the_replaced_logins_own_provider_decides_whether_it_is_ended() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let elsewhere = Provider::start().await;
    let elsewhere_issuer = elsewhere.state().issuer.clone();
    // Log in over one from `elsewhere`, or over the one there is.
    let replace = |from_elsewhere: bool| {
        let file = the_login(&sandbox);
        let mut login: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        if from_elsewhere {
            login["issuer"] = json!(elsewhere_issuer);
            fs::write(&file, login.to_string()).unwrap();
        }
        let mut cmd = unattended(&sandbox, &provider.parcel().uri());
        let out = pasting(&provider, cmd.args(["--provider", "test"]), |a| vec![a]);
        assert_code(&out, 0);
        let old = login["refresh_token"].as_str().unwrap().to_string();
        (old, stderr(&out))
    };
    let left = format!("note: the login this one replaces was not ended at {elsewhere_issuer}, ");
    log_in(&provider, &sandbox, &[]);

    let (first, said) = replace(false);
    let mut ended = vec![first];
    assert_eq!(provider.state().revoked, ended);
    assert!(!said.contains("note: "), "{said}");
    let (_, said) = replace(true);
    assert!(said.contains(&left), "not offered: {said}");

    let mut info = provider.info();
    let mut other = info["auth"]["providers"][0].clone();
    other["id"] = json!("other");
    other["cli"]["issuer"] = json!(elsewhere_issuer);
    other["cli"]["revokes_one"] = json!(false);
    let offered = info["auth"]["providers"].as_array_mut().unwrap();
    offered.push(other);
    provider.say(info).await;
    let (third, said) = replace(false);
    ended.push(third);
    assert_eq!(provider.state().revoked, ended);
    assert!(!said.contains("note: "), "{said}");
    let (_, said) = replace(true);
    assert!(said.contains(&left), "ends others: {said}");
    assert_eq!(provider.state().revoked, ended);
    assert_eq!(elsewhere.state().asked, [""; 0]);
}

/// One that lives on is no reason not to sign in, and it is said once.
#[tokio::test]
async fn a_replaced_login_that_cannot_be_ended_is_told() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let issuer = provider.state().issuer.clone();
    log_in(&provider, &sandbox, &[]);
    provider.state().ends_sign_ins = false;
    for (breaks, at) in [
        (false, format!("at {issuer} (")),
        (
            true,
            "at its provider (the login file could not be read".into(),
        ),
    ] {
        let file = the_login(&sandbox);
        let old = stored(&sandbox, "refresh_token");
        if breaks {
            fs::write(&file, "no login").unwrap();
        }
        let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
        assert_code(&out, 0);
        assert_eq!(stdout(&out), format!("Logged in to {server} as {EMAIL}\n"));
        let said = stderr(&out);
        let note = format!("note: the login this one replaces could not be ended {at}");
        assert!(said.contains(&note), "{said}");
        assert_eq!(said.matches("ended").count(), 1, "{said}");
        provider.assert_silent(&said);
        assert_ne!(stored(&sandbox, "refresh_token"), old);
    }
    assert_eq!(provider.state().revoked, [""; 0]);
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

// ---------------------------------------------------------------- using it

/// A command asks for a token for each request, and the provider only when the
/// one it has is about to end.
#[tokio::test]
async fn commands_use_the_login_and_refresh_it() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    for _ in 0..2 {
        assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
    }
    assert_eq!(provider.state().refreshes(), 0);

    provider.state().life = 30;
    log_in(&provider, &sandbox, &[]);
    let asked = provider.state().refreshes();
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
    assert_eq!(provider.state().refreshes(), asked + 1);
    // No request went out with a token that then had to be replaced.
    assert_eq!(asked_of_parcel(&provider).await.len(), 2 + 3);
}

/// A 401 to a token that looks good costs one refresh and one more try, whole:
/// an upload's files are read again.
#[tokio::test]
async fn a_refused_request_is_sent_once_more_with_a_new_token() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let stale = provider.state().accepted[0].clone();
    let old = stale.clone();
    let result = publish_result(&server, 1);
    Mock::given(method("POST"))
        .and(path("/api/v1/parcels"))
        .respond_with(move |request: &Request| match bearer(request) {
            Some(token) if token != old => ResponseTemplate::new(201).set_body_json(&result),
            _ => ResponseTemplate::new(401).set_body_json(error_body("stale", "Unauthorized")),
        })
        .expect(2)
        .mount(provider.parcel())
        .await;
    let page = format!("<title>Q3</title>{}", "x".repeat(300_000));
    let page = sandbox.write("index.html", page.as_bytes());
    let out = run(sandbox.parcel(&server).arg("publish").arg(&page));
    assert_code(&out, 0);
    assert_eq!(provider.state().refreshes(), 1);
    let sent = requests_to(provider.parcel(), "POST", "/api/v1/parcels").await;
    assert_ne!(bearer(&sent[1]).unwrap(), stale);
    let [first, second] = [parse_multipart(&sent[0]), parse_multipart(&sent[1])];
    assert_eq!(second[1].body, fs::read(&page).unwrap());
    assert_eq!(first[0].body, second[0].body);
}

/// A token that runs out while a command works is replaced before its next
/// request, and isn't sent again.
#[tokio::test]
async fn a_token_is_renewed_between_two_requests() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let first = stored(&sandbox, "access_token");
    let file = the_login(&sandbox);
    let old = move |_: &Request| {
        let mut login: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        login["expires_at"] = json!(1_700_000_000);
        fs::write(&file, login.to_string()).unwrap();
        ResponseTemplate::new(200).set_body_json(json!({}))
    };
    Mock::given(path("/api/v1/me"))
        .respond_with(old)
        .with_priority(1)
        .mount(provider.parcel())
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/parcels"))
        .respond_with(ResponseTemplate::new(201).set_body_json(publish_result(&server, 1)))
        .mount(provider.parcel())
        .await;
    let before = asked_of_parcel(&provider).await.len();
    let page = sandbox.write("index.html", b"<title>Q3</title>");
    assert_code(&run(sandbox.parcel(&server).arg("publish").arg(&page)), 0);
    let second = stored(&sandbox, "access_token");
    assert_ne!(first, second);
    let sent = asked_of_parcel(&provider).await.split_off(before);
    let at = |path: &str, token: String| (path.to_string(), Some(token));
    assert_eq!(
        sent,
        [at("/api/v1/me", first), at("/api/v1/parcels", second)]
    );
    assert_eq!(provider.state().refreshes(), 1);
}

/// A server that answers an upload it refuses at once and hangs up, as a
/// proxy may. Returns its address, and a count of the uploads begun.
fn impatient_server(provider: &Provider) -> (String, Arc<AtomicUsize>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let mut info = provider.info();
    info["auth"]["providers"][0]["cli"]["resource"] = json!(format!("{address}/api"));
    let (state, result) = (provider.shared(), publish_result(&address, 1));
    let uploads = Arc::new(AtomicUsize::new(0));
    let begun = uploads.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut from = BufReader::new(stream.unwrap());
            let (mut head, mut length) = (Vec::new(), 0);
            loop {
                let mut line = String::new();
                if from.read_line(&mut line).unwrap_or(0) < 3 {
                    break;
                }
                let line = line.trim().to_string();
                if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                    length = n.parse().unwrap();
                }
                head.push(line);
            }
            let Some(request) = head.first() else {
                continue;
            };
            let accepted = &state.lock().unwrap().accepted;
            let known = head.iter().any(|line| {
                let token = line.split_once("Bearer ").map(|(_, token)| token);
                token.is_some_and(|token| accepted.iter().any(|a| a == token))
            });
            let (status, body) = if request.contains(" /api/v1/info ") {
                (200, info.clone())
            } else if request.starts_with("POST ") {
                begun.fetch_add(1, Ordering::SeqCst);
                if known {
                    assert!(length > 0, "a body whose end is known");
                    let mut body = (&mut from).take(length);
                    std::io::copy(&mut body, &mut std::io::sink()).unwrap();
                    (201, result.clone())
                } else {
                    (401, error_body("stale", "Unauthorized"))
                }
            } else if known {
                (200, person())
            } else {
                (401, error_body("stale", "Unauthorized"))
            };
            let body = body.to_string();
            let answer = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\nconnection: close\r\n\
                 content-length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = from.get_mut().write_all(answer.as_bytes());
        }
    });
    (address, uploads)
}

/// The answer to an upload that is cut short is lost, so a token that is no
/// good is found out before one is begun.
#[tokio::test]
async fn an_upload_is_not_begun_with_a_refused_token() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let (server, uploads) = impatient_server(&provider);
    let out = pasting(&provider, &mut unattended(&sandbox, &server), |a| vec![a]);
    assert_code(&out, 0);
    let page = sandbox.write("index.html", &vec![b'x'; 12 * 1024 * 1024]);
    let publish = |env: &[(&str, &str)]| {
        let mut cmd = sandbox.parcel(&server);
        run(cmd.envs(env.iter().copied()).arg("publish").arg(&page))
    };

    // The login's token looks good here, and the server won't have it.
    provider.state().accepted.clear();
    assert_code(&publish(&[]), 0);
    assert_eq!(provider.state().refreshes(), 1);
    assert_eq!(uploads.load(Ordering::SeqCst), 1);

    let out = publish(&[("PARCEL_TOKEN", "no-good")]);
    assert_code(&out, 3);
    assert_eq!(
        stderr(&out).lines().last().unwrap(),
        "error: PARCEL_TOKEN was refused: unset it and run `parcel login`"
    );
    assert_eq!(uploads.load(Ordering::SeqCst), 1, "not begun");
}

/// A second 401 is the answer: exit 3. It never ends the sign-in, which may be
/// good at the provider while a server is rolled back.
#[tokio::test]
async fn a_server_that_refuses_a_login_does_not_end_it() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let before = asked_of_parcel(&provider).await.len();
    provider.state().me_answer = Some((401, error_body("no \u{1b}[2J thanks", "Unauthorized")));
    let out = run(sandbox.parcel(&server).arg("whoami"));
    assert_code(&out, 3);
    let said = stderr(&out);
    assert!(
        said.contains(&format!("{server} refused this sign-in: no \\u{{1b}}[2J")),
        "{said}"
    );
    assert!(said.contains("parcel login"), "{said}");
    provider.assert_silent(&said);
    assert_eq!(
        asked_of_parcel(&provider).await.len(),
        before + 2,
        "one try more, and no other"
    );
    assert_eq!(provider.state().refreshes(), 1);

    provider.state().me_answer = None;
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

/// `PARCEL_TOKEN` wins, goes out as it is, and is neither refreshed nor sent
/// again.
#[tokio::test]
async fn parcel_token_is_sent_as_it_is() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let (before, at_provider) = (
        asked_of_parcel(&provider).await.len(),
        provider.state().asked.len(),
    );
    let whoami = || {
        run(sandbox
            .parcel(&server)
            .env("PARCEL_TOKEN", " env-token\n")
            .arg("whoami"))
    };
    let out = whoami();
    assert_code(&out, 3);
    assert_eq!(
        stderr(&out),
        "error: PARCEL_TOKEN was refused: unset it and run `parcel login`\n"
    );
    provider.state().accepted.push("env-token".into());
    assert_code(&whoami(), 0);
    let sent = asked_of_parcel(&provider).await.split_off(before);
    let env = || ("/api/v1/me".to_string(), Some("env-token".to_string()));
    assert_eq!(sent, [env(), env()]);
    assert_eq!(provider.state().asked.len(), at_provider);
}

/// One that no header can carry is refused here, and not shown: it may be a
/// token with something around it.
#[tokio::test]
async fn a_parcel_token_that_is_none_is_never_sent() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    for text in ["Bearer env-token", "env-\ntoken", "env-tokén"] {
        let mut cmd = sandbox.parcel(&server);
        let out = run(cmd.env("PARCEL_TOKEN", text).arg("whoami"));
        assert_code(&out, 3);
        assert_eq!(
            stderr(&out),
            "error: PARCEL_TOKEN holds no token: unset it and run `parcel login`\n"
        );
    }
    assert_eq!(asked_of_parcel(&provider).await, []);
}

/// A file that is no login is one to make again, so it is exit code 3, and
/// `parcel login` replaces it.
#[tokio::test]
async fn a_damaged_login_asks_for_another() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    fs::write(the_login(&sandbox), "{").unwrap();
    let sent = asked_of_parcel(&provider).await.len();
    let out = run(sandbox.parcel(&server).arg("whoami"));
    assert_code(&out, 3);
    assert!(
        stderr(&out).ends_with("; run `parcel login` to replace it\n"),
        "{}",
        stderr(&out)
    );
    assert_eq!(asked_of_parcel(&provider).await.len(), sent);
    log_in(&provider, &sandbox, &[]);
    assert_code(&run(sandbox.parcel(&server).arg("whoami")), 0);
}

/// What an older parcel saved is no credential, for any command.
#[tokio::test]
async fn an_old_token_is_never_sent() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    sandbox.save_old_token(&server, OLD_TOKEN);
    for command in [
        &["whoami"][..],
        &["list", "--json"],
        &["delete", ID, "--yes"],
    ] {
        let out = run(sandbox.parcel(&server).args(command));
        assert_code(&out, 3);
        assert!(
            stderr(&out).contains("run `parcel login`"),
            "{}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), "");
    }
    // This one can be asked signed out, and is.
    assert_code(&run(sandbox.parcel(&server).args(["info", ID])), 4);
    let sent = asked_of_parcel(&provider).await;
    assert_eq!(sent, [(format!("/api/v1/parcels/{ID}"), None)]);

    let out = run(sandbox.parcel(&server).args(["config", "show"]));
    assert!(stdout(&out).contains("no longer used"), "{}", stdout(&out));
    assert!(!stdout(&out).contains("pcl_"), "{}", stdout(&out));
}

/// Each way a refresh fails has its exit code, and only the provider's word
/// that a sign-in is over ends it.
#[tokio::test]
async fn what_a_failed_refresh_says_and_keeps() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    // Used up as it comes: the next command must refresh, and has nothing to
    // fall back on.
    provider.state().life = 1;
    log_in(&provider, &sandbox, &[]);
    std::thread::sleep(Duration::from_millis(1100));
    let issuer = provider.state().issuer.clone();
    let error = |code: &str| {
        let why = "a sentence of the provider's";
        Some((400, json!({"error": code, "error_description": why})))
    };
    for (answer, code, says) in [
        (error("invalid_client"), 1, "isn't registered right"),
        (error("unauthorized_client"), 1, "isn't registered right"),
        (error("invalid_scope"), 1, "could not be renewed"),
        (Some((503, json!({}))), 1, "can't be reached"),
        (error("invalid_grant"), 3, "has ended; run `parcel login`"),
    ] {
        assert_eq!(credentials(&sandbox).len(), 1, "kept until now");
        provider.state().token_answer = answer;
        let out = run(sandbox.parcel(&server).arg("whoami"));
        assert_code(&out, code);
        let said = stderr(&out);
        assert!(said.contains(says), "{said}");
        assert!(code == 3 || said.contains(&issuer), "{said}");
        assert!(!said.contains("a sentence"), "{said}");
        assert_eq!(stdout(&out), "");
        provider.assert_silent(&said);
    }
    assert!(credentials(&sandbox).is_empty(), "the provider ended it");
    let out = run(sandbox.parcel(&server).arg("whoami"));
    assert_code(&out, 3);
    assert!(
        stderr(&out).starts_with("error: not logged in to"),
        "{}",
        stderr(&out)
    );
}

/// Neither another profile nor another server gets a login.
#[tokio::test]
async fn a_login_is_for_one_profile_at_one_server() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let elsewhere = MockServer::start().await;
    let out = run(sandbox.parcel(&elsewhere.uri()).arg("whoami"));
    assert_code(&out, 3);
    assert!(
        stderr(&out).contains(&format!("is logged in to {server}")),
        "{}",
        stderr(&out)
    );
    run(sandbox.parcel(&elsewhere.uri()).args(["info", ID]));
    let sent = elsewhere.received_requests().await.unwrap();
    assert!(
        !sent.is_empty() && sent.iter().all(|r| bearer(r).is_none()),
        "{sent:?}"
    );

    let out = run(sandbox
        .parcel(&server)
        .args(["whoami", "--profile", "other"]));
    assert_code(&out, 3);
    assert!(
        stderr(&out).contains("parcel login --profile other"),
        "{}",
        stderr(&out)
    );
    log_in(&provider, &sandbox, &["--profile", "other"]);
    assert_eq!(credentials(&sandbox).len(), 2);
}

/// A bearer token follows no redirect to another origin, and one at the server
/// itself is followed.
#[tokio::test]
async fn a_redirect_takes_the_token_nowhere_else() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let elsewhere = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&elsewhere)
        .await;
    let to = |address: String| ResponseTemplate::new(307).insert_header("location", address);
    Mock::given(path(format!("/api/v1/parcels/{ID}/versions")))
        .respond_with(to(format!("{}/api/v1/me", elsewhere.uri())))
        .mount(provider.parcel())
        .await;
    let out = run(sandbox.parcel(&server).args(["versions", ID]));
    assert_code(&out, 1);
    let said = stderr(&out);
    assert!(
        said.contains(&elsewhere.uri()) && said.contains("not followed"),
        "{said}"
    );
    assert_eq!(elsewhere.received_requests().await.unwrap().len(), 0);

    Mock::given(path(format!("/api/v1/parcels/{ID}")))
        .respond_with(to("/api/v1/me".into()))
        .mount(provider.parcel())
        .await;
    run(sandbox.parcel(&server).args(["info", ID]));
    let sent = asked_of_parcel(&provider).await;
    let (at, token) = sent.last().unwrap();
    assert!(at == "/api/v1/me" && token.is_some(), "{sent:?}");
}

// ---------------------------------------------------------------- leaving

#[tokio::test]
async fn logout_ends_and_forgets_the_login() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    let logout = || run(sandbox.parcel(&server).arg("logout"));
    let out = logout();
    assert_code(&out, 0);
    assert!(
        stdout(&out).starts_with("Not logged in to"),
        "{}",
        stdout(&out)
    );

    log_in(&provider, &sandbox, &[]);
    sandbox.save_old_token(&server, OLD_TOKEN);
    let refresh_token = stored(&sandbox, "refresh_token");
    let out = logout();
    assert_code(&out, 0);
    assert_eq!(stdout(&out), format!("Logged out of {server}\n"));
    // True of a server from before it stopped taking such tokens, and after.
    let note = format!(
        "saved in {}. It was not revoked: if its server still accepts such tokens, do that on the \
         web app's Tokens page\n",
        sandbox.config_path().display()
    );
    assert!(stderr(&out).contains(&note), "{}", stderr(&out));
    assert!(!stderr(&out).contains(OLD_TOKEN));
    assert!(credentials(&sandbox).is_empty());
    assert_eq!(provider.state().revoked, [refresh_token]);
    let config = fs::read_to_string(sandbox.config_path()).unwrap();
    assert!(
        !config.contains("token") && config.contains("server"),
        "{config}"
    );

    // The provider is away: it says so, and still forgets.
    log_in(&provider, &sandbox, &[]);
    provider.go_away().await;
    let out = logout();
    assert_code(&out, 0);
    let said = stderr(&out);
    assert!(
        said.contains("could not be ended at") && said.contains(&provider.state().issuer),
        "{said}"
    );
    provider.assert_silent(&said);
    assert!(credentials(&sandbox).is_empty());
}

#[tokio::test]
async fn config_show_names_the_account_and_the_issuer() {
    let (provider, sandbox) = (Provider::start().await, Sandbox::new());
    let server = provider.parcel().uri();
    log_in(&provider, &sandbox, &[]);
    let show = |env: &[(&str, &str)]| {
        let out = run(sandbox
            .parcel(&server)
            .envs(env.iter().copied())
            .args(["config", "show"]));
        assert_code(&out, 0);
        provider.assert_silent(&stdout(&out));
        stdout(&out)
    };
    let who = format!("{EMAIL}, signed in at {}", provider.state().issuer);
    let shown = show(&[]);
    assert!(shown.contains(&format!("login:    {who}\n")), "{shown}");
    let shown = show(&[("PARCEL_TOKEN", "env-token")]);
    assert!(
        shown.contains("PARCEL_TOKEN, sent as it is") && shown.contains(&who),
        "{shown}"
    );
    assert!(!shown.contains("env-token"), "{shown}");
}
