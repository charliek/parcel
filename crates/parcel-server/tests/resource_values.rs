//! The sign-in settings each environment runs with, read from the files that
//! configure it, through `Config::from_lookup`: the RFC 8707 `resource` sent to
//! slauth, and the command line's client and audience.
//!
//! slauth answers a `resource` it doesn't know with a bare JSON 400
//! (`invalid_target`), never a redirect, so a wrong value here would show
//! people raw JSON at sign-in; a wrong client or audience would refuse every
//! `parcel login`. These strings are slauth's `apps.yaml` (`parcel` →
//! `api.audience`, `api.resources`) and its `parcel-cli` entry in
//! `oauth_clients.json`, not values derived from ours.
//!
//! And Parcel's own two origins, in every file that sets them: the server
//! doesn't start with one that isn't exactly an origin.

use std::collections::HashMap;
use std::path::PathBuf;

use parcel_server::config::{Config, ProviderConfig};

const LOCAL: &str = "https://parcel.local.stridelabs.ai/api";
const STAGING: &str = "https://parcel-staging.stridelabs.ai/api";
const PRODUCTION: &str = "https://parcel.stridelabs.ai/api";

const CLI_CLIENT: &str = "parcel-cli";
const CLI_AUDIENCE: &str = "parcel";
/// What slauth lets `parcel-cli` ask for.
const CLI_REGISTERED_SCOPES: &str = "openid offline_access email profile parcel:read parcel:write";

fn repo_file(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// `KEY=value` lines (deploy/env.*, .env.example): comments and quotes off.
fn dotenv(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            let v = v.split(" #").next().unwrap_or_default().trim();
            Some((k.trim().to_string(), v.trim_matches('"').to_string()))
        })
        .collect()
}

/// `${VAR}` from `vars`, as deploy.sh's envsubst does. Variables deploy.sh
/// sets itself (`IMAGE`) are left as they are: no sign-in value uses them.
fn envsubst(text: &str, vars: &HashMap<String, String>) -> String {
    let mut out = text.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

/// The container's literal `env` entries (`- name:` then `value:`); entries
/// from secrets have no `value:` and are left out.
fn cloud_run_env(rendered: &str) -> HashMap<String, String> {
    let mut env = HashMap::new();
    let mut name: Option<String> = None;
    for line in rendered.lines().map(str::trim) {
        if let Some(n) = line.strip_prefix("- name: ") {
            name = Some(n.trim().to_string());
        } else if let (Some(v), Some(n)) = (line.strip_prefix("value: "), name.take()) {
            env.insert(n, v.trim().trim_matches('"').to_string());
        }
    }
    env
}

/// The `env:` map of prox.yaml's `backend` process.
fn prox_backend_env(prox: &str) -> HashMap<String, String> {
    let mut env = HashMap::new();
    let mut in_backend = false;
    let mut in_env = false;
    for line in prox.lines() {
        let indent = line.len() - line.trim_start().len();
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match indent {
            0 | 2 => {
                in_backend = line == "backend:";
                in_env = false;
            }
            4 => in_env = in_backend && line == "env:",
            _ if in_env => {
                if let Some((k, v)) = line.split_once(':') {
                    env.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
                }
            }
            _ => {}
        }
    }
    env
}

fn slauth(env: HashMap<String, String>) -> ProviderConfig {
    let config = Config::from_lookup(move |k| env.get(k).cloned()).expect("the config loads");
    config
        .provider("slauth")
        .expect("slauth is a provider")
        .clone()
}

/// The client, the audience and the resource are one app's at slauth: the
/// `aud` parcel demands is the one slauth puts in `parcel-cli`'s tokens, the
/// scopes are ones it may ask for, and the resource is parcel's API there.
fn assert_command_line(provider: &ProviderConfig, resource: &str) {
    assert_eq!(provider.resource.as_deref(), Some(resource));
    let cli = provider.cli.as_ref().expect("command-line sign-in is on");
    assert_eq!(cli.client_id, CLI_CLIENT);
    assert_eq!(cli.audience, CLI_AUDIENCE);
    assert_ne!(cli.client_id, provider.client_id);
    let registered: Vec<_> = CLI_REGISTERED_SCOPES.split(' ').collect();
    for scope in cli.scopes.split(' ') {
        assert!(registered.contains(&scope), "slauth doesn't grant {scope}");
    }
    for needed in ["offline_access", "parcel:read", "parcel:write"] {
        assert!(cli.scopes.split(' ').any(|s| s == needed), "{needed}");
    }
    assert!(cli.revokes_one, "slauth ends one sign-in at a time");
}

/// One of the manifests, rendered as deploy.sh renders it, plus the two values
/// that come from Secret Manager.
fn rendered(manifest: &str, env_file: &str) -> HashMap<String, String> {
    let vars = dotenv(&repo_file(env_file));
    assert!(vars.contains_key("APP_DOMAIN"), "{env_file}");
    let mut env = cloud_run_env(&envsubst(&repo_file(manifest), &vars));
    env.insert(
        "DATABASE_URL".into(),
        "postgres://u@db.invalid/parcel".into(),
    );
    env.insert(
        "PARCEL_CONTENT_SIGNING_KEY".into(),
        "test-signing-key-0123456789abcdef0123456789".into(),
    );
    env
}

const SERVICE: &str = "deploy/cloud-run-service.yaml";
const MIGRATE_JOB: &str = "deploy/cloud-run-migrate-job.yaml";

fn deployed(env_file: &str) -> ProviderConfig {
    slauth(rendered(SERVICE, env_file))
}

#[test]
fn production_sends_slauths_production_resource_and_takes_its_cli() {
    assert_command_line(&deployed("deploy/env.production"), PRODUCTION);
}

/// Cloud Logging reads a line's level only from the `severity` this format
/// writes, and the smoke and /deploy_app filter on it.
#[test]
fn cloud_run_logs_in_cloud_loggings_format() {
    for manifest in ["service", "migrate-job"] {
        let file = format!("deploy/cloud-run-{manifest}.yaml");
        let env = cloud_run_env(&repo_file(&file));
        assert_eq!(
            env.get("LOG_FORMAT").map(String::as_str),
            Some("cloud"),
            "{file}"
        );
    }
}

/// parcel has no staging deployment, but deploy/env.staging exists: if it
/// is ever used, it must name staging's resource, not production's.
#[test]
fn staging_would_send_slauths_staging_resource() {
    assert_command_line(&deployed("deploy/env.staging"), STAGING);
}

/// The local stack under prox: `.env` (as `.env.example` describes it),
/// overridden by prox.yaml's `backend.env`, which is where the values live
/// so that an older `.env` gets them too.
#[test]
fn local_sends_slauths_local_resource_and_takes_its_cli() {
    let prox = prox_backend_env(&repo_file("prox.yaml"));
    let example = dotenv(&repo_file(".env.example"));
    // Each file alone says it, so neither can be wrong under the other's cover.
    for (file, env) in [("prox.yaml", &prox), (".env.example", &example)] {
        for (name, value) in [
            ("AUTH_SLAUTH_RESOURCE", LOCAL),
            ("AUTH_SLAUTH_CLI_CLIENT_ID", CLI_CLIENT),
            ("AUTH_SLAUTH_CLI_AUDIENCE", CLI_AUDIENCE),
        ] {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{file}");
        }
    }
    let mut env = example;
    env.extend(prox);
    assert_command_line(&slauth(env), LOCAL);
}

/// The `--set-env-vars` of the one command in a document.
fn gcloud_env(text: &str) -> HashMap<String, String> {
    let lists: Vec<&str> = text
        .split("--set-env-vars ")
        .skip(1)
        .filter_map(|rest| rest.split_whitespace().next())
        .collect();
    assert_eq!(lists.len(), 1, "one command");
    lists[0]
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
}

const OUR_ORIGINS: [&str; 2] = ["PARCEL_APP_ORIGIN", "PARCEL_CONTENT_ORIGIN"];

/// The two origins as a script sets them: `NAME="…${port}"` in a shell's,
/// `"NAME": f"…{port}"` in Python's, or there the name of a variable that has
/// such a string. The port is filled in, as each run takes a free one. A line
/// that is a comment sets nothing.
fn script_origins(text: &str) -> HashMap<String, String> {
    let lines = || text.lines().map(str::trim).filter(|l| !l.starts_with('#'));
    let quoted = |s: &str| Some(s.split('"').nth(1)?.to_string());
    let mut env = HashMap::new();
    for name in OUR_ORIGINS {
        let set: Vec<&str> = lines()
            .filter_map(|line| line.split_once(name).map(|(_, rest)| rest))
            .filter_map(|rest| rest.strip_prefix('=').or_else(|| rest.strip_prefix("\": ")))
            .collect();
        // A second one would be hidden behind the first.
        assert!(set.len() < 2, "{name} is set twice");
        let Some(value) = set.first() else { continue };
        let value = quoted(value).or_else(|| {
            let variable = format!("{} = ", value.trim_end_matches(','));
            let line = lines().find(|l| l.starts_with(&variable))?;
            quoted(line)
        });
        if let Some(value) = value {
            let value = value.replace("${port}", "8106").replace("{port}", "8106");
            env.insert(name.to_string(), value);
        }
    }
    env
}

/// Which of the two `env` doesn't set: a blank one is unset, for the server.
fn unset(env: &HashMap<String, String>) -> Vec<&'static str> {
    let set = |name: &&str| env.get(*name).is_some_and(|v| !v.trim().is_empty());
    OUR_ORIGINS.into_iter().filter(|name| !set(name)).collect()
}

/// What the server makes of the two in `env`, which has to have both: one that
/// is missing would load too, as the default.
fn our_origins(source: &str, env: &HashMap<String, String>) -> [String; 2] {
    assert_eq!(unset(env), [""; 0], "{source} doesn't set these");
    let config =
        Config::from_lookup(|k| env.get(k).cloned()).unwrap_or_else(|e| panic!("{source}: {e}"));
    [config.app_origin_str(), config.content_origin_str()]
}

#[test]
fn every_file_sets_origins_the_server_takes() {
    let stridelabs = |app: &str, content: &str| {
        [app, content].map(|host| format!("https://{host}.stridelabs.ai"))
    };
    for (env_file, app, content) in [
        ("deploy/env.production", "parcel", "parcelcontent"),
        (
            "deploy/env.staging",
            "parcel-staging",
            "parcelcontent-staging",
        ),
    ] {
        for manifest in [SERVICE, MIGRATE_JOB] {
            assert_eq!(
                our_origins(
                    &format!("{manifest} with {env_file}"),
                    &rendered(manifest, env_file)
                ),
                stridelabs(app, content),
                "{manifest} with {env_file}"
            );
        }
    }

    let readme = "deploy/README.md";
    let mut env = gcloud_env(&repo_file(readme));
    env.retain(|name, _| OUR_ORIGINS.contains(&name.as_str()));
    assert_eq!(
        our_origins(readme, &env),
        stridelabs("parcel", "parcelcontent")
    );

    let local = stridelabs("parcel.local", "parcelcontent.local");
    let example = ".env.example";
    assert_eq!(our_origins(example, &dotenv(&repo_file(example))), local);
    let default = Config::default();
    let default = [default.app_origin_str(), default.content_origin_str()];
    let env = OUR_ORIGINS.map(String::from).into_iter().zip(default);
    assert_eq!(our_origins("the defaults", &env.collect()), local);

    for script in [
        "scripts/e2e-stack.sh",
        "tests/functional/conftest.py",
        "tests/functional/test_startup.py",
    ] {
        assert_eq!(
            our_origins(script, &script_origins(&repo_file(script))),
            ["http://localhost:8106", "http://127.0.0.1:8106"],
            "{script}"
        );
    }
}

/// The readers above find what they look for (a broken reader would make
/// every test here vacuous or fail for the wrong reason).
#[test]
fn the_readers_read() {
    let vars = dotenv("A=1 # note\n# B=2\nC=\"x y\"\n");
    assert_eq!(vars.get("A").map(String::as_str), Some("1"));
    assert_eq!(vars.get("C").map(String::as_str), Some("x y"));
    assert!(!vars.contains_key("B") && !vars.contains_key("# B"));
    let env = cloud_run_env(
        "- name: X\n  value: https://a/api\n- name: S\n  valueFrom:\n- name: Y\n  value: \"2\"\n",
    );
    assert_eq!(env.get("X").map(String::as_str), Some("https://a/api"));
    assert_eq!(env.get("Y").map(String::as_str), Some("2"));
    assert!(!env.contains_key("S"));
    let prox = prox_backend_env(
        "processes:\n  backend:\n    cmd: x\n    env:\n      K: v\n  frontend: y\nother:\n  env:\n    Z: z\n",
    );
    assert_eq!(prox.len(), 1);
    assert_eq!(prox.get("K").map(String::as_str), Some("v"));
    let command = gcloud_env("run \\\n  --set-env-vars A=1,B=https://b \\\n  --c D=2\n");
    assert_eq!(command.len(), 2);
    assert_eq!(command.get("B").map(String::as_str), Some("https://b"));
    for text in [
        "  PARCEL_APP_ORIGIN=\"http://a:${port}\" \\\n  PARCEL_CONTENT_ORIGIN=\"http://b\" \\\n",
        "  \"PARCEL_APP_ORIGIN\": f\"http://a:{port}\",\n  \"PARCEL_CONTENT_ORIGIN\": \"http://b\",\n",
        "x = f\"http://a:{port}\"\nenv = {\n  \"PARCEL_APP_ORIGIN\": x,\n  \"PARCEL_CONTENT_ORIGIN\": \"http://b\",\n",
    ] {
        let env = script_origins(text);
        let found = OUR_ORIGINS.map(|name| env.get(name).map(String::as_str));
        assert_eq!(found, [Some("http://a:8106"), Some("http://b")], "{text}");
    }
    let commented = "  # PARCEL_APP_ORIGIN=\"http://a\" \\\n  PARCEL_CONTENT_ORIGIN=\"http://b\"\n";
    assert_eq!(unset(&script_origins(commented)), ["PARCEL_APP_ORIGIN"]);
    let commented = "# x = \"http://a\"\n  \"PARCEL_APP_ORIGIN\": x,\n  # \"PARCEL_CONTENT_ORIGIN\": \"http://b\",\n";
    assert_eq!(unset(&script_origins(commented)), OUR_ORIGINS);
    // Replaced, and the old one left as a comment.
    let both = "#PARCEL_APP_ORIGIN=\"http://old\"\nPARCEL_APP_ORIGIN=\"http://a\"\n";
    let both = script_origins(both);
    assert_eq!(
        both.get("PARCEL_APP_ORIGIN").map(String::as_str),
        Some("http://a")
    );
    // An empty one counts as none, as it does for the server.
    let example = dotenv("PARCEL_APP_ORIGIN=\nPARCEL_CONTENT_ORIGIN=\" \"  # later\n");
    assert_eq!(example.len(), 2);
    assert_eq!(unset(&example), OUR_ORIGINS);
}
