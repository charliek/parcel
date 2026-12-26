//! What the CLI's integration tests share: the binary in a sandbox, a server
//! that speaks some of `/api/v1`, a sign-in provider and a terminal. No Docker,
//! nothing of one system: CI runs these on macOS too.
#![allow(dead_code)]

pub mod provider;
pub mod terminal;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};
use wiremock::{MockServer, Request};

pub const ID: &str = "abcdefghijkm";

pub struct Sandbox {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // macOS keeps temporary files behind a symbolic link.
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        Sandbox { _dir: dir, root }
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_dir().join("config.toml")
    }

    pub fn write(&self, rel: &str, contents: &[u8]) -> PathBuf {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    /// A `parcel` command isolated from the developer's environment.
    pub fn parcel(&self, server: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_parcel"));
        for var in [
            "PARCEL_SERVER",
            "PARCEL_PROFILE",
            "PARCEL_TOKEN",
            "PARCEL_PROJECT",
            "XDG_CONFIG_HOME",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_GLOBAL",
            "SSH_CONNECTION",
            "SSH_TTY",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(var);
        }
        cmd.env("HOME", self.home())
            .env("PARCEL_CONFIG_DIR", self.config_dir())
            .env("PARCEL_SERVER", server)
            .current_dir(&self.root)
            .stdin(Stdio::null());
        cmd
    }

    /// The API token that parcel 0.2 kept for `server` in the default profile.
    pub fn save_old_token(&self, server: &str, token: &str) {
        fs::create_dir_all(self.config_dir()).unwrap();
        fs::write(
            self.config_path(),
            format!("[profiles.default]\nserver = \"{server}\"\ntoken = \"{token}\"\n"),
        )
        .unwrap();
        fs::set_permissions(self.config_path(), fs::Permissions::from_mode(0o600)).unwrap();
    }
}

pub fn run(cmd: &mut Command) -> Output {
    cmd.output().expect("failed to run the parcel binary")
}

/// Run with `input` on stdin (the sandbox default is no stdin at all).
pub fn run_with_stdin(cmd: &mut Command, input: &str) -> Output {
    use std::io::Write;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run the parcel binary");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

pub fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[track_caller]
pub fn assert_code(out: &Output, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "unexpected exit status\n--- stdout\n{}\n--- stderr\n{}",
        stdout(out),
        stderr(out)
    );
}

pub fn limits() -> Value {
    json!({
        "max_entry_bytes": 16 * 1024 * 1024,
        "max_file_bytes": 15 * 1024 * 1024,
        "max_upload_bytes": 64 * 1024 * 1024,
        "max_files_per_upload": 256,
        "max_files_per_version": 512,
        "max_version_bytes": 256 * 1024 * 1024,
        "user_quota_bytes": 2_i64 * 1024 * 1024 * 1024,
    })
}

pub fn server_info(server: &str, limits: Value) -> Value {
    json!({
        "name": "parcel",
        "version": "0.1.0",
        "app_origin": server,
        "content_origin": "http://content.invalid",
        "auth": {"mode": "oidc", "providers": [{"id": "okta", "label": "Acme Okta"}]},
        "allow_public": true,
        "limits": limits,
        "allowed_extensions": ["html", "js", "css"],
    })
}

pub fn summary(server: &str, version: i32) -> Value {
    json!({
        "id": ID,
        "title": "Q3 report",
        "description": "",
        "visibility": "private",
        "current_version": version,
        "entry": "index.html",
        "file_count": 2,
        "total_bytes": 2048,
        "created_at": "2026-10-01T12:00:00Z",
        "updated_at": "2026-10-15T12:00:00Z",
        "url": format!("{server}/p/{ID}"),
        "open_comments": 2,
    })
}

pub fn version_detail(version: i32, files: Value) -> Value {
    json!({
        "version": version,
        "entry": "index.html",
        "label": null,
        "file_count": files.as_array().unwrap().len(),
        "total_bytes": 2048,
        "created_at": "2026-10-15T12:00:00Z",
        "files": files,
    })
}

pub fn publish_result(server: &str, version: i32) -> Value {
    json!({
        "parcel": summary(server, version),
        "version": version_detail(version, json!([])),
    })
}

pub fn error_body(message: &str, kind: &str) -> Value {
    json!({"error": {"message": message, "type": kind}})
}

pub async fn requests_to(server: &MockServer, verb: &str, url_path: &str) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == verb && r.url.path() == url_path)
        .collect()
}

#[derive(Debug)]
pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

pub fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

pub fn disposition_param(disposition: &str, key: &str) -> Option<String> {
    let marker = format!("{key}=\"");
    let start = disposition.find(&marker)? + marker.len();
    let rest = &disposition[start..];
    Some(rest[..rest.find('"')?].to_string())
}

/// A small multipart/form-data parser, enough to assert what the CLI sent.
pub fn parse_multipart(request: &Request) -> Vec<Part> {
    let content_type = request
        .headers
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        content_type.starts_with("multipart/form-data"),
        "{content_type}"
    );
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .unwrap()
        .trim_matches('"');
    let delimiter = format!("--{boundary}").into_bytes();
    let body = &request.body;

    let mut parts = Vec::new();
    let mut pos = find(body, &delimiter, 0).expect("no opening boundary") + delimiter.len();
    loop {
        if body[pos..].starts_with(b"--") {
            break; // closing delimiter
        }
        pos += 2; // CRLF after the delimiter
        let headers_end = find(body, b"\r\n\r\n", pos).unwrap();
        let headers = String::from_utf8(body[pos..headers_end].to_vec()).unwrap();
        let next = find(body, &delimiter, headers_end).unwrap();
        let content = body[headers_end + 4..next - 2].to_vec(); // strip CRLF before delimiter

        let mut disposition = String::new();
        let mut part_type = None;
        for line in headers.split("\r\n") {
            let (key, value) = line.split_once(':').unwrap();
            match key.to_ascii_lowercase().as_str() {
                "content-disposition" => disposition = value.trim().to_string(),
                "content-type" => part_type = Some(value.trim().to_string()),
                _ => {}
            }
        }
        parts.push(Part {
            name: disposition_param(&disposition, "name").unwrap(),
            filename: disposition_param(&disposition, "filename"),
            content_type: part_type,
            body: content,
        });
        pos = next + delimiter.len();
    }
    parts
}

/// Stand-in browser openers, first on `PATH`: they open nothing, and add each
/// address to the file that [`opened`] reads.
pub fn no_browser(sandbox: &Sandbox) -> std::ffi::OsString {
    let dir = sandbox.root.join("no-browser");
    fs::create_dir_all(&dir).unwrap();
    for opener in [
        "xdg-open",
        "gio",
        "gnome-open",
        "kde-open",
        "wslview",
        "open",
    ] {
        let stub = dir.join(opener);
        let record = r#"printf '%s\n' "$1" >> "$(dirname "$0")/opened""#;
        fs::write(&stub, format!("#!/bin/sh\n{record}\n")).unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut path = dir.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    path
}

/// What [`no_browser`]'s openers were asked to open.
pub fn opened(sandbox: &Sandbox) -> Vec<String> {
    let seen = fs::read_to_string(sandbox.root.join("no-browser/opened")).unwrap_or_default();
    seen.lines().map(String::from).collect()
}
