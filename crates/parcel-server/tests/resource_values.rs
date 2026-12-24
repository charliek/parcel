//! The RFC 8707 `resource` each environment's web sign-in sends to slauth,
//! read from the files that configure it, through `Config::from_lookup`.
//!
//! slauth answers a `resource` it doesn't know with a bare JSON 400
//! (`invalid_target`), never a redirect, so a wrong value here would show
//! people raw JSON at sign-in. These strings are slauth's `apps.yaml`
//! (`parcel` → `api.resources`), not values derived from ours.

use std::collections::HashMap;
use std::path::PathBuf;

use parcel_server::config::Config;

const LOCAL: &str = "https://parcel.local.stridelabs.ai/api";
const STAGING: &str = "https://parcel-staging.stridelabs.ai/api";
const PRODUCTION: &str = "https://parcel.stridelabs.ai/api";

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

fn slauth_resource(env: HashMap<String, String>) -> Option<String> {
    let config = Config::from_lookup(move |k| env.get(k).cloned()).expect("the config loads");
    config
        .provider("slauth")
        .expect("slauth is a provider")
        .resource
        .clone()
}

/// Cloud Run, rendered as deploy.sh renders it, plus the two values that
/// come from Secret Manager.
fn deployed(env_file: &str) -> Option<String> {
    let vars = dotenv(&repo_file(env_file));
    assert!(vars.contains_key("APP_DOMAIN"), "{env_file}");
    let mut env = cloud_run_env(&envsubst(
        &repo_file("deploy/cloud-run-service.yaml"),
        &vars,
    ));
    env.insert(
        "DATABASE_URL".into(),
        "postgres://u@db.invalid/parcel".into(),
    );
    env.insert(
        "PARCEL_CONTENT_SIGNING_KEY".into(),
        "test-signing-key-0123456789abcdef0123456789".into(),
    );
    slauth_resource(env)
}

#[test]
fn production_sends_slauths_production_resource() {
    assert_eq!(
        deployed("deploy/env.production").as_deref(),
        Some(PRODUCTION)
    );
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
    assert_eq!(deployed("deploy/env.staging").as_deref(), Some(STAGING));
}

/// The local stack under prox: `.env` (as `.env.example` describes it),
/// overridden by prox.yaml's `backend.env`, which is where the value lives
/// so that an older `.env` gets it too.
#[test]
fn local_sends_slauths_local_resource() {
    let prox = prox_backend_env(&repo_file("prox.yaml"));
    assert_eq!(
        prox.get("AUTH_SLAUTH_RESOURCE").map(String::as_str),
        Some(LOCAL)
    );
    let mut env = dotenv(&repo_file(".env.example"));
    assert_eq!(
        env.get("AUTH_SLAUTH_RESOURCE").map(String::as_str),
        Some(LOCAL),
        ".env.example"
    );
    env.extend(prox);
    assert_eq!(slauth_resource(env).as_deref(), Some(LOCAL));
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
}
