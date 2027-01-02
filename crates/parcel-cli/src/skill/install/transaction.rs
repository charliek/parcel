//! Stage on the destination filesystem. Keep both backups until
//! the caller verifies the final link, including when only its target changed.
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tempfile::TempDir;

use super::{directory::Directory, inspect, status, MARKER, SKILL_FILES};

pub(super) struct Change<'a> {
    path: &'a Path,
    previous: Option<Metadata>,
    target: Option<&'a Path>,
    /// Take it away, and put nothing in its place.
    remove: bool,
}

impl<'a> Change<'a> {
    pub fn skill(path: &'a Path, previous: Option<Metadata>) -> Self {
        Self {
            path,
            previous,
            target: None,
            remove: false,
        }
    }

    pub fn remove(path: &'a Path, found: &Metadata) -> Self {
        Self {
            path,
            previous: Some(found.clone()),
            target: None,
            remove: true,
        }
    }

    pub fn link(path: &'a Path, previous: Option<Metadata>, target: &'a Path) -> Self {
        Self {
            path,
            previous,
            target: Some(target),
            remove: false,
        }
    }

    fn stage(self) -> Result<Swap<'a>> {
        let parent = Directory::open(self.path.parent().unwrap(), true)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".parcel-install-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let temp = builder.tempdir_in(parent.staging_parent()?)?;
        let workspace = Directory::open(temp.path(), false)?;
        let new = temp.path().join("new");
        if self.remove {
            return Ok(Swap {
                parent,
                workspace,
                staged: None,
                change: self,
                temp,
                backed_up: false,
                installed: false,
                checked: Vec::new(),
            });
        }
        if let Some(target) = self.target {
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &new)?;
            #[cfg(windows)]
            std::os::windows::fs::symlink_dir(target, &new)?;
        } else {
            fs::create_dir(&new)?;
            for file in SKILL_FILES {
                let path = new.join(file.path);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, file.contents)?;
            }
            fs::write(new.join(MARKER), status::marker())?;
        }
        Ok(Swap {
            parent,
            workspace,
            staged: Some(fs::symlink_metadata(new)?),
            change: self,
            temp,
            backed_up: false,
            installed: false,
            checked: Vec::new(),
        })
    }
}

struct Swap<'a> {
    parent: Directory,
    workspace: Directory,
    /// What goes in its place. None for a removal.
    staged: Option<Metadata>,
    change: Change<'a>,
    temp: TempDir,
    backed_up: bool,
    installed: bool,
    /// What a removal without `force` found in the copy, and may delete.
    checked: Vec<(PathBuf, bool)>,
}

impl Swap<'_> {
    fn apply(&mut self) -> Result<()> {
        // From here on the workspace can hold the previous installation.
        // Never let a dropped TempDir silently discard it on an error.
        self.temp.disable_cleanup(true);
        if let Some(previous) = &self.change.previous {
            self.parent.check("parcel", previous)?;
            self.parent.move_to("parcel", &self.workspace, "old")?;
            self.backed_up = true;
            self.workspace.check("old", previous)?;
        }
        if self.staged.is_some() {
            self.workspace.move_to("new", &self.parent, "parcel")?;
            self.installed = true;
        }
        Ok(())
    }

    fn verify(&mut self, force: bool) -> Result<()> {
        self.parent.verify()?;
        if let Some(staged) = &self.staged {
            self.parent.check("parcel", staged)?;
        }
        self.workspace.verify()?;
        // An open handle to the original directory can still be used to
        // add files during staging. Recheck after moving it out of the way.
        let old = self.workspace.path.join("old");
        if let (true, Some(found)) = (self.change.remove, &self.change.previous) {
            if found.is_dir() {
                self.checked = status::check_removable(&old, found, self.change.path, force)?;
            }
        } else if self.backed_up && self.change.target.is_none() && !force {
            inspect(&old).context("previous skill changed during install")?;
        }
        Ok(())
    }

    // A forced replacement or removal may intentionally contain arbitrary
    // files. Another version may have written files that this one doesn't know,
    // so any other removal deletes what was just checked, and nothing added since.
    // Every other directory we discard must consist of known files only.
    fn cleanup(&self, rollback: bool, force: bool) -> Result<()> {
        self.workspace.verify()?;
        #[cfg(unix)]
        if let Some((name, expected)) = if rollback {
            self.staged.as_ref().map(|staged| ("new", staged))
        } else if self.backed_up {
            self.change.previous.as_ref().map(|old| ("old", old))
        } else {
            None
        } {
            self.workspace.check(name, expected)?;
            if !expected.is_dir() {
                self.workspace.unlink(name)?;
            } else if !rollback && force {
                fs::remove_dir_all(self.workspace.path.join(name))?;
            } else if !rollback && self.change.remove {
                self.workspace.remove_listed(name, &self.checked)?;
            } else {
                self.workspace.remove_managed(name)?;
            }
        }
        #[cfg(unix)]
        fs::remove_dir(self.temp.path())?;
        #[cfg(not(unix))]
        fs::remove_dir_all(self.temp.path())?;
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        if self.installed {
            let staged = self.staged.as_ref().context("nothing was staged")?;
            self.parent.check("parcel", staged)?;
            self.parent.move_to("parcel", &self.workspace, "new")?;
        }
        if self.backed_up {
            self.workspace.move_to("old", &self.parent, "parcel")?;
        }
        self.workspace.verify()?;
        let Some(staged) = &self.staged else {
            return Ok(());
        };
        self.workspace.check("new", staged)?;
        if self.change.target.is_none() {
            inspect(&self.workspace.path.join("new"))
                .context("preserving unexpected skill contents")?;
        }
        Ok(())
    }
}

pub(super) fn commit(
    changes: Vec<Change<'_>>,
    force: bool,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut swaps = Vec::new();
    for change in changes {
        let dest = change.path;
        swaps.push(
            change
                .stage()
                .with_context(|| format!("staging {}", dest.display()))?,
        );
    }
    let result = swaps
        .iter_mut()
        .try_for_each(|swap| {
            swap.apply().with_context(|| {
                let verb = if swap.change.remove {
                    "removing"
                } else {
                    "installing"
                };
                format!("{verb} {}", swap.change.path.display())
            })
        })
        .and_then(|()| verify())
        .and_then(|()| swaps.iter_mut().try_for_each(|swap| swap.verify(force)));
    if let Err(mut error) = result {
        for mut swap in swaps.into_iter().rev() {
            swap.temp.disable_cleanup(true);
            if let Err(restore) = swap.restore().and_then(|()| swap.cleanup(true, force)) {
                let saved = swap.temp.keep();
                error = error.context(format!(
                    "rollback failed for {}: {restore:#}. Recovery directory: {}",
                    swap.change.path.display(),
                    saved.display()
                ));
            }
        }
        return Err(error);
    }
    let mut failures = Vec::new();
    for swap in swaps {
        if let Err(error) = swap.cleanup(false, force) {
            failures.push(format!("{}: {error:#}", swap.temp.path().display()));
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "done, but could not clean up {}",
        failures.join(", ")
    );
    Ok(())
}
