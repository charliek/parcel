//! What is installed, whether it was edited or is outdated, and removing it.
//! The JSON and the fingerprint follow the convention that every CLI with a
//! skill shares (charliek/agent-skills, `skills/cli-skills`, section 3).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::transaction::{self, Change};
use super::{metadata, read_small, same_directory, slot, MARKER, VERSION};
use crate::skill::{agents_skill_dir, home_dir, SKILL_FILES};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// A directory with this CLI's marker.
    Managed,
    Missing,
    /// Something that this CLI didn't write.
    Unmanaged,
}

#[derive(Debug, Serialize)]
pub struct Status {
    cli: &'static str,
    version: &'static str,
    scope: &'static str,
    pub skills: [Entry; 1],
    pub update: Vec<&'static str>,
    pub remove: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    skill: &'static str,
    pub state: State,
    pub dir: PathBuf,
    /// The Claude link, when it leads to `dir`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<PathBuf>,
    /// Set when the copy is managed.
    #[serde(flatten)]
    pub copy: Option<Copy>,
}

/// A managed copy, next to its marker and to what this binary ships.
#[derive(Debug, Serialize)]
pub struct Copy {
    pub installed_version: String,
    /// `None`, and null in JSON, when nothing shows what was written.
    pub edited: Option<bool>,
    /// This binary ships other files than it last wrote.
    pub outdated: bool,
}

#[derive(Debug, Serialize)]
pub struct Removal {
    cli: &'static str,
    version: &'static str,
    scope: &'static str,
    pub skills: [Removed; 1],
}

#[derive(Debug, Serialize)]
pub struct Removed {
    skill: &'static str,
    pub status: &'static str,
    pub dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<PathBuf>,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [entry] = &self.skills;
        let dir = entry.dir.display();
        let Some(copy) = &entry.copy else {
            return match entry.state {
                State::Missing => writeln!(f, "{NAME} skill is not installed at {dir}"),
                _ => writeln!(f, "{dir} was not written by {CLI}"),
            };
        };
        write!(f, "{NAME} skill {} at {dir}", copy.installed_version)?;
        if copy.outdated {
            write!(f, ", outdated")?;
        }
        match copy.edited {
            Some(false) => {}
            Some(true) => write!(f, ", edited")?,
            None => write!(f, ", possibly edited")?,
        }
        writeln!(f)?;
        match &entry.link {
            Some(link) => writeln!(f, "  linked at {}", link.display()),
            None => Ok(()),
        }
    }
}

impl fmt::Display for Removal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [gone] = &self.skills;
        if gone.status == ABSENT {
            return writeln!(f, "{NAME} skill is not installed at {}", gone.dir.display());
        }
        writeln!(f, "removed {}", gone.dir.display())?;
        match &gone.link {
            Some(link) => writeln!(f, "removed {}", link.display()),
            None => Ok(()),
        }
    }
}

const CLI: &str = "parcel";
const NAME: &str = "parcel";
const ABSENT: &str = "absent";
const MANAGED: &str = "managed by parcel skill install (";

/// One of the two places an install writes to: as shown, and resolved.
struct Place {
    path: PathBuf,
    real: PathBuf,
    found: Option<Metadata>,
}

impl Place {
    fn new(path: PathBuf, project: bool) -> Result<Self> {
        let real = slot(&path, project)?;
        let found = metadata(&real)?;
        Ok(Self { path, real, found })
    }
}

/// The copy, and the Claude link when it leads to the copy or to where that
/// would be. An install without the link never looks at `.claude`, so a layout
/// there that Parcel can't use must not stand in the way of the copy.
fn places(root: &Path, project: bool) -> Result<(Place, Option<Place>)> {
    let dir = Place::new(agents_skill_dir(root), project)?;
    let link = Place::new(root.join(".claude/skills/parcel"), project)
        .ok()
        .filter(|link| link.found.as_ref().is_some_and(Metadata::is_symlink))
        .filter(|link| {
            if dir.found.is_some() {
                return same_directory(&link.real, &dir.real).unwrap_or(false);
            }
            fs::read_link(&link.real).is_ok_and(|to| {
                let to = link.real.parent().unwrap().join(to);
                to.file_name() == dir.real.file_name()
                    && slot(&to, false).is_ok_and(|to| to == dir.real)
            })
        });
    Ok((dir, link))
}

fn root(project: bool) -> Result<PathBuf> {
    if project {
        Ok(std::env::current_dir()?)
    } else {
        home_dir()
    }
}

pub fn status(project: bool) -> Result<Status> {
    status_at(&root(project)?, project)
}

fn status_at(root: &Path, project: bool) -> Result<Status> {
    let (dir, link) = places(root, project)?;
    let (state, copy) = inspect_copy(&dir.real, dir.found.as_ref())?;
    let entry = Entry {
        skill: NAME,
        state,
        dir: dir.path,
        link: link
            .filter(|_| state != State::Missing)
            .map(|link| link.path),
        copy,
    };
    let (update, remove) = commands(project, &entry);
    Ok(Status {
        cli: CLI,
        version: VERSION,
        scope: scope(project),
        skills: [entry],
        update,
        remove,
    })
}

pub fn uninstall(project: bool, force: bool) -> Result<Removal> {
    uninstall_at(&root(project)?, project, force)
}

/// Look at the copy and the link to it before changing either.
fn uninstall_at(root: &Path, project: bool, force: bool) -> Result<Removal> {
    let (dir, link) = places(root, project)?;
    let mut changes = Vec::new();
    if let Some(found) = &dir.found {
        check_removable(&dir.real, found, &dir.path, force)?;
        changes.push(Change::remove(&dir.real, found));
    }
    if let Some((link, found)) = link.as_ref().and_then(|l| Some((l, l.found.as_ref()?))) {
        changes.push(Change::remove(&link.real, found));
    }
    let status = if changes.is_empty() {
        ABSENT
    } else {
        "removed"
    };
    if !changes.is_empty() {
        transaction::commit(changes, force, || Ok(()))?;
    }
    Ok(Removal {
        cli: CLI,
        version: VERSION,
        scope: scope(project),
        skills: [Removed {
            skill: NAME,
            status,
            dir: dir.path,
            link: link.map(|link| link.path),
        }],
    })
}

fn scope(project: bool) -> &'static str {
    if project {
        "project"
    } else {
        "user"
    }
}

/// The installer's marker. Its last line ends like the first one does, because
/// versions from before the fingerprint check how a marker ends.
pub(super) fn marker() -> String {
    format!("{MANAGED}{VERSION})\nfiles sha256 ({})\n", shipped())
}

pub(super) fn is_marker(bytes: &[u8]) -> bool {
    bytes.starts_with(MANAGED.as_bytes()) && bytes.ends_with(b")\n")
}

fn marked_fingerprint(marker: &str) -> Option<&str> {
    marker.lines().find_map(|line| {
        let sum = line.strip_prefix("files sha256 (")?.strip_suffix(')')?;
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        (sum.len() == 64 && sum.bytes().all(hex)).then_some(sum)
    })
}

/// The fingerprint of the files in this binary.
fn shipped() -> String {
    let sums = SKILL_FILES
        .iter()
        .map(|f| (f.path.to_owned(), sha256(f.contents.as_bytes())));
    fingerprint(&sums.collect())
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The SHA-256 of what sha256sum prints for the files, in the order of their
/// paths. Keys are paths with `/`.
fn fingerprint(sums: &BTreeMap<String, String>) -> String {
    let lines: String = sums
        .iter()
        .map(|(path, sum)| format!("{sum}  {path}\n"))
        .collect();
    sha256(lines.as_bytes())
}

/// What is in a skill directory.
pub(super) struct Tree {
    pub fingerprint: String,
    /// Every path in it, the marker too, and whether it is a directory. A
    /// directory comes before what it holds.
    pub entries: Vec<(PathBuf, bool)>,
}

/// The files in `root`, or `None` when something there is not a plain file
/// that this CLI could have written.
pub(super) fn read_tree(root: &Path) -> Result<Option<Tree>> {
    fn walk(
        dir: &Path,
        prefix: &str,
        sums: &mut BTreeMap<String, String>,
        entries: &mut Vec<(PathBuf, bool)>,
    ) -> Result<bool> {
        let found = fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
        for entry in found {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Ok(false);
            };
            let path = format!("{prefix}{name}");
            let kind = entry.file_type()?;
            entries.push((PathBuf::from(&path), kind.is_dir()));
            if kind.is_dir() {
                if !walk(&entry.path(), &format!("{path}/"), sums, entries)? {
                    return Ok(false);
                }
            } else if !kind.is_file() {
                return Ok(false);
            } else if path != MARKER && name != ".DS_Store" {
                // No file that an install writes is near this large.
                if entry.metadata()?.len() > 4 << 20 {
                    return Ok(false);
                }
                let bytes = read_small(&entry.path(), false)
                    .with_context(|| format!("reading {}", entry.path().display()))?;
                sums.insert(path, sha256(&bytes));
            }
        }
        Ok(true)
    }
    let (mut sums, mut entries) = (BTreeMap::new(), Vec::new());
    let plain = walk(root, "", &mut sums, &mut entries)?;
    Ok(plain.then(|| Tree {
        fingerprint: fingerprint(&sums),
        entries,
    }))
}

/// What is at `dir`, where `found` is its own metadata.
fn inspect_copy(dir: &Path, found: Option<&Metadata>) -> Result<(State, Option<Copy>)> {
    let Some(found) = found else {
        return Ok((State::Missing, None));
    };
    let Some(marker) = read_marker(dir, found)? else {
        return Ok((State::Unmanaged, None));
    };
    let copy = compare(&marker, read_tree(dir)?.as_ref());
    Ok((State::Managed, Some(copy)))
}

/// The marker of the copy at `dir`, or `None` when this CLI didn't write it.
fn read_marker(dir: &Path, found: &Metadata) -> Result<Option<String>> {
    let marker = dir.join(MARKER);
    if !found.is_dir() || !marker.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Ok(None);
    }
    let marker = read_small(&marker, false).context("reading the marker")?;
    Ok(String::from_utf8(marker)
        .ok()
        .filter(|text| is_marker(text.as_bytes())))
}

fn compare(marker: &str, now: Option<&Tree>) -> Copy {
    let now = now.map(|tree| tree.fingerprint.as_str());
    let ours = shipped();
    let (edited, outdated) = match marked_fingerprint(marker) {
        Some(wrote) => (Some(now != Some(wrote)), wrote != ours),
        None if now == Some(ours.as_str()) => (Some(false), false),
        None => (None, true),
    };
    let head = marker.lines().next().unwrap_or_default();
    Copy {
        installed_version: head[MANAGED.len()..].trim_end_matches(')').to_owned(),
        edited,
        outdated,
    }
}

/// An error unless the copy at `at` may be removed. `shown` is where it was
/// installed. Without `force`, returns what is in it, so that no more than
/// that goes. With `force` the marker alone decides: everything goes, files
/// that can't be read too.
pub(super) fn check_removable(
    at: &Path,
    found: &Metadata,
    shown: &Path,
    force: bool,
) -> Result<Vec<(PathBuf, bool)>> {
    let shown = shown.display();
    let Some(marker) = read_marker(at, found)? else {
        bail!("{shown} was not written by {CLI}, so it stays");
    };
    if force {
        return Ok(Vec::new());
    }
    let tree = read_tree(at)?;
    let copy = compare(&marker, tree.as_ref());
    ensure!(
        copy.edited.is_some(),
        "{shown} may have been edited since {CLI} wrote it, use --force to remove it"
    );
    ensure!(
        copy.edited == Some(false),
        "{shown} was edited since {CLI} wrote it, use --force to remove it"
    );
    Ok(tree.map(|tree| tree.entries).unwrap_or_default())
}

/// The commands that bring the copy up to date and take it away. Installing
/// again leaves the link as it is, made or not.
fn commands(project: bool, entry: &Entry) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut update = vec![CLI, "skill", "install"];
    let mut remove = vec![CLI, "skill", "uninstall"];
    if project {
        update.push("--project");
        remove.push("--project");
    }
    match (project, entry.link.is_some()) {
        (true, true) => update.push("--claude"),
        (false, false) if entry.state != State::Missing => update.push("--no-claude"),
        _ => {}
    }
    (update, remove)
}
