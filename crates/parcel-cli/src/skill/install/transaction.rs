//! Stage outside the scanned skills/ directory. Keep both backups until
//! the caller verifies the final link, including when only its target changed.
use std::fs::{self, Metadata};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use tempfile::TempDir;

use super::{metadata, MARKER, SKILL_FILES, STAMP};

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
        let parent = self.path.parent().unwrap();
        fs::create_dir_all(parent)?;
        ensure!(
            parent.canonicalize()? == parent,
            "skill parent changed during install"
        );
        let temp = tempfile::Builder::new()
            .prefix(".parcel-install-")
            .tempdir_in(
                parent
                    .parent()
                    .context("cannot stage outside filesystem root")?,
            )?;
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
            staged: fs::symlink_metadata(new)?,
            change: self,
            temp,
            backed_up: false,
            installed: false,
        })
    }
}

struct Swap<'a> {
    staged: Metadata,
    change: Change<'a>,
    temp: TempDir,
    backed_up: bool,
    installed: bool,
}

// Never overwrite a new occupant, including on rollback.
fn move_into_empty(from: &Path, to: &Path) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        ensure!(metadata(to)?.is_none(), "{} already exists", to.display());
        fs::rename(from, to)?;
    }
    Ok(())
}

fn check_identity(dest: &Path, previous: &Metadata) -> Result<()> {
    let now = metadata(dest)?.context("destination disappeared during install")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            (previous.dev(), previous.ino()) == (now.dev(), now.ino()),
            "destination changed during install"
        );
    }
    Ok(())
}

impl Swap<'_> {
    fn apply(&mut self) -> Result<()> {
        let dest = self.change.path;
        if let Some(previous) = &self.change.previous {
            check_identity(dest, previous)?;
            fs::rename(dest, self.temp.path().join("old"))?;
            self.backed_up = true;
        }
        move_into_empty(&self.temp.path().join("new"), dest)?;
        self.installed = true;
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        if self.installed {
            check_identity(self.change.path, &self.staged)?;
            fs::rename(self.change.path, self.temp.path().join("new"))?;
        }
        if self.backed_up {
            move_into_empty(&self.temp.path().join("old"), self.change.path)?;
        }
        Ok(())
    }
}

pub(super) fn commit(changes: Vec<Change<'_>>, verify: impl FnOnce() -> Result<()>) -> Result<()> {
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
        .and_then(|()| verify());
    if let Err(mut error) = result {
        for swap in swaps.into_iter().rev() {
            if let Err(restore) = swap.restore() {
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
    for swap in swaps {
        let path = swap.temp.path().to_owned();
        swap.temp
            .close()
            .with_context(|| format!("installed but could not clean up {}", path.display()))?;
    }
    Ok(())
}
