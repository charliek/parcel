//! Anchor both sides of a swap. Once opened, an ancestor rename must not
//! redirect a move or its rollback to another tree.
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Result};

#[cfg(unix)]
use {
    rustix::fs::{mkdirat, openat, statat, AtFlags, Mode, OFlags},
    rustix::io::Errno,
    std::os::unix::fs::MetadataExt,
};

pub(super) struct Directory {
    pub path: PathBuf,
    #[cfg(unix)]
    file: fs::File,
}

impl Directory {
    pub fn open(path: &Path, create: bool) -> Result<Self> {
        #[cfg(unix)]
        {
            // Preflight has already resolved allowed dotfiles symlinks.
            // Walk the physical path one component at a time, including
            // when a parent needs to be created.
            let mut file = fs::File::open("/")?;
            let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            for name in path.strip_prefix("/")?.iter() {
                let child = match openat(&file, name, flags, Mode::empty()) {
                    Err(Errno::NOENT) if create => {
                        match mkdirat(&file, name, Mode::from_raw_mode(0o755)) {
                            Ok(()) | Err(Errno::EXIST) => (),
                            Err(e) => return Err(e.into()),
                        }
                        openat(&file, name, flags, Mode::empty())?
                    }
                    result => result?,
                };
                file = child.into();
            }
            Ok(Self {
                file,
                path: path.to_owned(),
            })
        }
        #[cfg(not(unix))]
        {
            if create {
                fs::create_dir_all(path)?;
            }
            Ok(Self {
                path: path.to_owned(),
            })
        }
    }

    pub fn verify(&self) -> Result<()> {
        #[cfg(unix)]
        {
            let pin = self.file.metadata()?;
            let now = Self::open(&self.path, false)?.file.metadata()?;
            ensure!(
                (pin.dev(), pin.ino()) == (now.dev(), now.ino()),
                "directory changed during install: {}",
                self.path.display()
            );
        }
        Ok(())
    }

    pub fn check(&self, name: &str, expected: &Metadata) -> Result<()> {
        #[cfg(unix)]
        {
            let now = statat(&self.file, name, AtFlags::SYMLINK_NOFOLLOW)?;
            ensure!(
                now.st_dev as u64 == expected.dev() && now.st_ino as u64 == expected.ino(),
                "destination changed during install: {}",
                self.path.join(name).display()
            );
        }
        #[cfg(not(unix))]
        ensure!(
            self.path.join(name).symlink_metadata()?.file_type() == expected.file_type(),
            "destination changed during install"
        );
        Ok(())
    }

    pub fn move_to(&self, from: &str, dest: &Self, to: &str) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{renameat_with, RenameFlags};
            renameat_with(&self.file, from, &dest.file, to, RenameFlags::NOREPLACE)?;
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            ensure!(
                super::metadata(&dest.path.join(to))?.is_none(),
                "destination occupied"
            );
            fs::rename(self.path.join(from), dest.path.join(to))?;
        }
        Ok(())
    }

    pub fn staging_parent(&self) -> Result<&Path> {
        let outside = self.path.parent().unwrap_or(&self.path);
        #[cfg(unix)]
        if self.file.metadata()?.dev() != fs::metadata(outside)?.dev() {
            // The scan root itself is a mount. Keep new/ and old/ one
            // level below a private directory with no direct SKILL.md.
            return Ok(&self.path);
        }
        Ok(outside)
    }
}

// An open descriptor to a moved skill still permits new entries after
// inspection. Unlink only bundled names, then rmdir. An unexpected file
// makes rmdir fail and survives in the reported recovery directory.
#[cfg(unix)]
impl Directory {
    pub fn unlink(&self, name: &str) -> Result<()> {
        rustix::fs::unlinkat(&self.file, name, AtFlags::empty())?;
        Ok(())
    }

    pub fn remove_managed(&self, name: &str) -> Result<()> {
        use rustix::fs::unlinkat;
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let root = openat(&self.file, name, flags, Mode::empty())?;
        let mut parents = std::collections::BTreeSet::new();
        for path in super::SKILL_FILES
            .iter()
            .map(|file| file.path)
            .chain([super::MARKER])
        {
            let path = Path::new(path);
            let mut parent = root.try_clone()?;
            let mut prefix = PathBuf::new();
            let mut missing = false;
            for part in path.parent().unwrap().iter() {
                prefix.push(part);
                match openat(&parent, part, flags, Mode::empty()) {
                    Ok(child) => {
                        parents.insert(prefix.clone());
                        parent = child;
                    }
                    Err(Errno::NOENT) => {
                        missing = true;
                        break;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            if !missing {
                match unlinkat(&parent, path.file_name().unwrap(), AtFlags::empty()) {
                    Ok(()) | Err(Errno::NOENT) => (),
                    Err(e) => return Err(e.into()),
                }
            }
        }
        for parent in parents.iter().rev() {
            unlinkat(&root, parent, AtFlags::REMOVEDIR)?;
        }
        unlinkat(&self.file, name, AtFlags::REMOVEDIR)?;
        Ok(())
    }
}
