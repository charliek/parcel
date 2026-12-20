//! Stage on the destination filesystem. Keep both backups until
//! the caller verifies the final link, including when only its target changed.
use std::fs::{self, Metadata};
use std::path::Path;

use anyhow::{Context, Result};
use tempfile::TempDir;

use super::{directory::Directory, inspect, MARKER, SKILL_FILES, STAMP};

pub(super) struct Change<'a> {
    path: &'a Path,
    previous: Option<Metadata>,
    target: Option<&'a Path>,
}

impl<'a> Change<'a> {
    pub fn skill(path: &'a Path, previous: Option<Metadata>) -> Self {
        Self {
            path,
            previous,
            target: None,
        }
    }

    pub fn link(path: &'a Path, previous: Option<Metadata>, target: &'a Path) -> Self {
        Self {
            path,
            previous,
            target: Some(target),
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
            fs::write(new.join(MARKER), STAMP)?;
        }
        Ok(Swap {
            parent,
            workspace,
            staged: fs::symlink_metadata(new)?,
            change: self,
            temp,
            backed_up: false,
            installed: false,
        })
    }
}

struct Swap<'a> {
    parent: Directory,
    workspace: Directory,
    staged: Metadata,
    change: Change<'a>,
    temp: TempDir,
    backed_up: bool,
    installed: bool,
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
        self.workspace.move_to("new", &self.parent, "parcel")?;
        self.installed = true;
        Ok(())
    }

    fn verify(&self, force: bool) -> Result<()> {
        self.parent.verify()?;
        self.parent.check("parcel", &self.staged)?;
        self.workspace.verify()?;
        // An open handle to the original directory can still be used to
        // add files during staging. Recheck after moving it out of the way.
        if self.backed_up && self.change.target.is_none() && !force {
            inspect(&self.workspace.path.join("old"))
                .context("previous skill changed during install")?;
        }
        Ok(())
    }

    // A forced replacement may intentionally contain arbitrary files.
    // Every other directory we discard must consist of known files only.
    fn cleanup(&self, rollback: bool, force: bool) -> Result<()> {
        self.workspace.verify()?;
        #[cfg(unix)]
        if rollback || self.backed_up {
            let name = if rollback { "new" } else { "old" };
            let expected = if rollback {
                &self.staged
            } else {
                self.change.previous.as_ref().unwrap()
            };
            self.workspace.check(name, expected)?;
            if !expected.is_dir() {
                self.workspace.unlink(name)?;
            } else if rollback || !force {
                self.workspace.remove_managed(name)?;
            } else {
                fs::remove_dir_all(self.workspace.path.join(name))?;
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
            self.parent.check("parcel", &self.staged)?;
            self.parent.move_to("parcel", &self.workspace, "new")?;
        }
        if self.backed_up {
            self.workspace.move_to("old", &self.parent, "parcel")?;
        }
        self.workspace.verify()?;
        self.workspace.check("new", &self.staged)?;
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
            swap.apply()
                .with_context(|| format!("installing {}", swap.change.path.display()))
        })
        .and_then(|()| verify())
        .and_then(|()| swaps.iter().try_for_each(|swap| swap.verify(force)));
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
        "installed but could not clean up {}",
        failures.join(", ")
    );
    Ok(())
}
