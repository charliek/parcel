//! Bakes the build's identity into the binary for `GET /version`.
//!
//! `PARCEL_VERSION` / `PARCEL_COMMIT` come from the release build (the Docker
//! image's build args; its context has no `.git`). Without them a local build
//! reports `dev` and the checkout's HEAD, so a local smoke run can compare the
//! running build's commit with the release tag's commit.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PARCEL_VERSION");
    println!("cargo:rerun-if-env-changed=PARCEL_COMMIT");

    let version = non_empty_env("PARCEL_VERSION").unwrap_or_else(|| "dev".into());
    let commit = non_empty_env("PARCEL_COMMIT")
        .or_else(git_head)
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=PARCEL_VERSION={version}");
    println!("cargo:rustc-env=PARCEL_COMMIT={commit}");

    rerun_when_head_moves();
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Stdout of `git <args>` run in the crate dir, trimmed; `None` on any failure.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn git_head() -> Option<String> {
    git(&["rev-parse", "HEAD"])
}

/// Rebuild when HEAD moves: the worktree's HEAD file (a branch switch), the
/// ref it points at (a new commit) and `packed-refs` (after `git gc`).
/// `.git` is a file in a worktree, so ask git where these live instead of
/// guessing. Only existing paths are emitted: cargo reruns every build for a
/// missing one.
fn rerun_when_head_moves() {
    let mut paths = vec![git_path("HEAD"), git_path("packed-refs")];
    if let Some(head_ref) = git(&["rev-parse", "--symbolic-full-name", "HEAD"]) {
        if head_ref != "HEAD" {
            paths.push(git_path(&head_ref));
        }
    }
    for path in paths.into_iter().flatten() {
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// `git rev-parse --git-path`, made absolute (git prints it relative to the cwd).
fn git_path(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(git(&["rev-parse", "--git-path", name])?);
    if path.is_absolute() {
        return Some(path);
    }
    let dir = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    Some(Path::new(&dir).join(path))
}
