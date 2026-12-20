//! Plan both destinations before writing anything. Only the two standard
//! skill slots are ours to swap. An explicit --dir is a file export.
use std::fs::{self, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::Serialize;

use super::{agents_skill_dir, home_dir, SKILL_FILES};
use crate::cli::SkillInstallArgs;

mod directory;
mod transaction;
use transaction::Change;

const MARKER: &str = ".parcel-managed";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const STAMP: &str = concat!(
    "managed by parcel skill install (",
    env!("CARGO_PKG_VERSION"),
    ")\n"
);

#[derive(Debug, Serialize)]
pub struct Report {
    skill: &'static str,
    version: &'static str,
    pub scope: &'static str,
    pub status: &'static str,
    pub dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<PathBuf>,
    files: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

impl Report {
    fn new(scope: &'static str, dir: PathBuf) -> Self {
        Self {
            skill: "parcel",
            version: VERSION,
            scope,
            dir,
            status: "unchanged",
            link: None,
            target: None,
            note: None,
            files: SKILL_FILES.iter().map(|f| f.path).collect(),
        }
    }
}

pub fn install(args: SkillInstallArgs) -> Result<Report> {
    if let Some(dir) = args.dir {
        return export(&std::path::absolute(dir)?, args.force);
    }
    let root = if args.project {
        std::env::current_dir()?
    } else {
        home_dir()?
    };
    let link = if args.project {
        args.claude
    } else {
        !args.no_claude
    };
    install_at(&root, args.project, link, args.force)
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("inspecting {}", path.display())),
    }
}

// Resolve existing ancestors, allowing a missing suffix. Never resolve a
// destination leaf: even a foreign symlink occupies a slot of its own.
fn physical_parent(parent: &Path, project: bool) -> Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for part in parent.components() {
        if part == std::path::Component::ParentDir {
            resolved.pop();
            continue;
        }
        resolved.push(part);
        if let Some(meta) = metadata(&resolved)? {
            if meta.is_symlink() {
                ensure!(
                    !project,
                    "refusing symlinked project parent {}",
                    resolved.display()
                );
                resolved = resolved
                    .canonicalize()
                    .with_context(|| format!("resolving {}", resolved.display()))?;
                ensure!(
                    resolved.is_dir(),
                    "{} is not a directory",
                    resolved.display()
                );
            } else {
                ensure!(meta.is_dir(), "{} is not a directory", resolved.display());
            }
        }
    }
    Ok(resolved)
}

fn slot(path: &Path, project: bool) -> Result<PathBuf> {
    Ok(physical_parent(path.parent().unwrap(), project)?.join("parcel"))
}

fn relative(from: &Path, to: &Path) -> PathBuf {
    let common = from
        .components()
        .zip(to.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut path: PathBuf = from.components().skip(common).map(|_| "..").collect();
    path.extend(to.components().skip(common));
    path
}

// Compare metadata without opening a foreign link target (e.g. a FIFO).
fn same_directory(a: &Path, b: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = fs::metadata(a)?;
        let b = fs::metadata(b)?;
        Ok(a.is_dir() && (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
    #[cfg(not(unix))]
    {
        Ok(a.is_dir() && a.canonicalize()? == b.canonicalize()?)
    }
}

fn check_overlap(dir: &Path, link: &Path) -> Result<()> {
    let a = dir.parent().unwrap();
    let b = link.parent().unwrap();
    let alias = a.try_exists()? && b.try_exists()? && same_directory(a, b)?;
    ensure!(
        !alias && !dir.starts_with(link) && !link.starts_with(dir),
        "overlapping skill destinations {} and {} (try --no-claude)",
        dir.display(),
        link.display()
    );
    Ok(())
}

// The settings file can be a dotfiles symlink. Skill files must be regular
// files inside the install. Bound the read even if the file grows underneath us.
fn read_small(path: &Path, follow: bool) -> Result<Vec<u8>> {
    const LIMIT: u64 = 4 << 20;
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = OFlags::NONBLOCK;
        if !follow {
            flags |= OFlags::NOFOLLOW;
        }
        options.custom_flags(flags.bits() as i32);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= LIMIT,
        "expected a regular file up to 4 MiB"
    );
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "file exceeds 4 MiB");
    Ok(data)
}

fn plugin_note(root: &Path) -> Option<&'static str> {
    let data = read_small(&root.join(".claude/settings.json"), true).ok()?;
    let settings: serde_json::Value = serde_json::from_slice(&data).ok()?;
    (settings["enabledPlugins"]["parcel@parcel"] == true).then_some(
        "Claude Code also has parcel@parcel enabled. To avoid duplicates, remove the Parcel symlink and use --no-claude on future installs, or uninstall that plugin.")
}

// A marker grants ownership of the bundled paths only, never adjacent
// user files. A missing bundled file can be restored on refresh.
fn inspect(dir: &Path) -> Result<bool> {
    let marker = read_small(&dir.join(MARKER), false)
        .context("missing or unreadable .parcel-managed marker")?;
    ensure!(
        marker.starts_with(b"managed by parcel skill install (") && marker.ends_with(b")\n"),
        "invalid ownership marker"
    );
    let mut current = marker == STAMP.as_bytes();
    let mut seen = 0;
    for entry in walkdir::WalkDir::new(dir)
        .min_depth(1)
        .follow_root_links(false)
    {
        let entry = entry?;
        let rel = entry.path().strip_prefix(dir)?;
        if entry.file_type().is_dir()
            && SKILL_FILES
                .iter()
                .any(|f| Path::new(f.path).starts_with(rel) && Path::new(f.path) != rel)
        {
            continue;
        }
        ensure!(
            entry.file_type().is_file(),
            "unexpected entry {}",
            rel.display()
        );
        if rel == Path::new(MARKER) {
            continue;
        }
        let file = SKILL_FILES
            .iter()
            .find(|f| Path::new(f.path) == rel)
            .with_context(|| format!("extra file {}", rel.display()))?;
        current &= read_small(entry.path(), false)? == file.contents.as_bytes();
        seen += 1;
    }
    Ok(current && seen == SKILL_FILES.len())
}

// A managed link may be dangling after a user removed the canonical copy.
// Accept its physical slot even then, but normalize old absolute targets.
fn link_is_current(
    link: &Path,
    old: Option<&Metadata>,
    dir: &Path,
    target: &Path,
    force: bool,
) -> Result<bool> {
    let Some(meta) = old else { return Ok(false) };
    if meta.is_symlink() {
        let raw = fs::read_link(link)?;
        if raw == target {
            return Ok(true);
        }
        let dest = link.parent().unwrap().join(raw);
        let points_to_slot = dest.file_name().is_some_and(|name| name == "parcel")
            && slot(&dest, false).is_ok_and(|path| path == dir);
        if points_to_slot || same_directory(link, dir).unwrap_or(false) {
            return Ok(false);
        }
    }
    ensure!(
        force,
        "refusing to replace {} (back it up before using --force, or pass --no-claude)",
        link.display()
    );
    Ok(false)
}

fn install_at(root: &Path, project: bool, claude: bool, force: bool) -> Result<Report> {
    let mut report = Report::new(
        if project { "project" } else { "user" },
        agents_skill_dir(root),
    );
    let dir = slot(&report.dir, project)?;
    let link = if claude {
        let path = root.join(".claude/skills/parcel");
        let real = slot(&path, project)?;
        check_overlap(&dir, &real)?;
        report.link = Some(path);
        report.target = Some(relative(real.parent().unwrap(), &dir));
        Some(real)
    } else {
        None
    };

    let existing = metadata(&dir)?;
    let current = match &existing {
        None => false,
        Some(meta) => {
            let state = if meta.is_dir() {
                inspect(&dir)
            } else {
                Err(anyhow::anyhow!("not a directory"))
            };
            if force {
                state.unwrap_or(false)
            } else {
                state.with_context(|| {
                    format!(
                        "refusing to replace {} (back it up before using --force)",
                        dir.display()
                    )
                })?
            }
        }
    };
    let mut fresh = existing.is_none();
    let mut changes = Vec::new();
    if !current {
        changes.push(Change::skill(&dir, existing));
    }
    if let (Some(link), Some(target)) = (&link, &report.target) {
        let old = metadata(link)?;
        fresh &= old.is_none();
        if !link_is_current(link, old.as_ref(), &dir, target, force)? {
            changes.push(Change::link(link, old, target));
        }
        if !project {
            report.note = plugin_note(root);
        }
    }

    if !changes.is_empty() {
        transaction::commit(changes, force, || {
            ensure!(
                report.dir.is_dir() && report.dir.canonicalize()? == dir,
                "skill directory changed during install"
            );
            if let Some(link) = &report.link {
                ensure!(
                    link.is_symlink() && same_directory(link, &dir)?,
                    "verifying {}",
                    link.display()
                );
            }
            Ok(())
        })?;
        report.status = if fresh { "installed" } else { "updated" };
    }
    Ok(report)
}

// Preserve the old --dir contract, including --dir . and unrelated files.
// Never replace the directory itself, even with --force.
fn export(dir: &Path, force: bool) -> Result<Report> {
    let mut report = Report::new("custom", dir.to_owned());
    let mut writes = Vec::new();
    let mut fresh = true;
    for file in SKILL_FILES {
        let path = dir.join(file.path);
        for parent in path.ancestors().skip(1).take_while(|p| p.starts_with(dir)) {
            ensure!(
                metadata(parent)?.is_none_or(|m| m.is_dir()),
                "expected a directory at {}",
                parent.display()
            );
        }
        if let Some(meta) = metadata(&path)? {
            fresh = false;
            ensure!(
                meta.is_file(),
                "expected a regular file at {}",
                path.display()
            );
            if read_small(&path, false).is_ok_and(|data| data == file.contents.as_bytes()) {
                continue;
            }
            ensure!(
                force,
                "{} differs, pass --force to overwrite",
                path.display()
            );
        }
        writes.push((path, file.contents));
    }
    if !writes.is_empty() {
        report.status = if fresh { "installed" } else { "updated" };
    }
    for (path, contents) in writes {
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(contents.as_bytes())?;
        tmp.persist(path)?;
    }
    Ok(report)
}

#[cfg(all(test, unix))]
mod tests;
