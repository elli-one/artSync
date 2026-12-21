//! Access to the target for the executor.
//!
//! Everything is done relative to a handle of the target directory that is opened once.
//! If the device disappears or something else is mounted over it during a run, nothing can
//! end up on another filesystem. Symlinks within the target are never followed.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rustix::fs::{AtFlags, CWD, Mode, OFlags, ResolveFlags, Stat};
use rustix::io::Errno;

pub(crate) fn open_root(path: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::openat(CWD, path, DIR, Mode::empty())?)
}

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

/// Directories that were made writable for the run, with their original permissions.
pub(crate) type Unlocked = Mutex<BTreeMap<PathBuf, Mode>>;

/// Opens directories below the target; remembers the last one, as consecutive items are
/// usually in the same directory.
pub(crate) struct Dirs<'a> {
    root: &'a OwnedFd,
    resolve: ResolveFlags,
    unlocked: Option<&'a Unlocked>,
    last: Option<(PathBuf, Arc<OwnedFd>)>,
}

/// An entry given by its directory and its name in it.
#[derive(Clone)]
pub(crate) struct Place {
    pub dir: Arc<OwnedFd>,
    pub name: OsString,
}

impl Place {
    pub fn sibling(&self, name: impl Into<OsString>) -> Self {
        Self {
            dir: Arc::clone(&self.dir),
            name: name.into(),
        }
    }

    pub fn stat(&self) -> io::Result<Stat> {
        Ok(rustix::fs::statat(
            &self.dir,
            &self.name,
            AtFlags::SYMLINK_NOFOLLOW,
        )?)
    }

    pub fn exists(&self) -> io::Result<bool> {
        match self.stat() {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn rename_to(&self, to: &Self) -> io::Result<()> {
        Ok(rustix::fs::renameat(
            &self.dir, &self.name, &to.dir, &to.name,
        )?)
    }

    pub fn unlink(&self) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(
            &self.dir,
            &self.name,
            AtFlags::empty(),
        )?)
    }

    pub fn rmdir(&self) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(
            &self.dir,
            &self.name,
            AtFlags::REMOVEDIR,
        )?)
    }

    /// A path for calls that do not accept directory handles.
    pub fn proc_path(&self) -> PathBuf {
        proc_path(&*self.dir, &self.name)
    }
}

pub(crate) fn proc_path(dir: &impl AsFd, name: impl AsRef<Path>) -> PathBuf {
    Path::new("/proc/self/fd")
        .join(dir.as_fd().as_raw_fd().to_string())
        .join(name)
}

impl<'a> Dirs<'a> {
    pub fn new(root: &'a OwnedFd, one_filesystem: bool, unlocked: Option<&'a Unlocked>) -> Self {
        let mut resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
        if one_filesystem {
            resolve |= ResolveFlags::NO_XDEV;
        }
        Self {
            root,
            resolve,
            unlocked,
            last: None,
        }
    }

    /// Must be called after creating, renaming or removing a directory.
    pub fn forget(&mut self) {
        self.last = None;
    }

    pub fn open(&mut self, rel: &Path) -> io::Result<Arc<OwnedFd>> {
        if let Some((path, fd)) = &self.last
            && path == rel
        {
            return Ok(Arc::clone(fd));
        }
        let path = if rel.as_os_str().is_empty() {
            Path::new(".")
        } else {
            rel
        };
        let fd = loop {
            match rustix::fs::openat2(self.root, path, DIR, Mode::empty(), self.resolve) {
                // Something was renamed at the same time; the kernel asks to try again.
                Err(Errno::AGAIN) => {}
                r => break r?,
            }
        };
        self.unlock(&fd, rel)?;
        let fd = Arc::new(fd);
        self.last = Some((rel.to_owned(), Arc::clone(&fd)));
        Ok(fd)
    }

    /// Directories that are read-only in the source are so in the target as well. To
    /// change their contents, they have to be writable for a moment.
    fn unlock(&self, fd: &OwnedFd, rel: &Path) -> io::Result<()> {
        let Some(unlocked) = self.unlocked else {
            return Ok(());
        };
        let st = rustix::fs::fstat(fd)?;
        let mode = Mode::from_raw_mode(st.st_mode);
        if mode.contains(Mode::WUSR | Mode::XUSR) || !rel.components().any(|_| true) {
            return Ok(());
        }
        let me = rustix::process::geteuid();
        if me.is_root() || st.st_uid != me.as_raw() {
            return Ok(());
        }
        let mut map = unlocked.lock().expect("no panic while holding the lock");
        rustix::fs::fchmod(fd, mode | Mode::RWXU)?;
        map.entry(rel.to_owned()).or_insert(mode);
        Ok(())
    }

    pub fn place(&mut self, rel: &Path) -> io::Result<Place> {
        let name = rel
            .file_name()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(Place {
            dir: self.open(rel.parent().unwrap_or(Path::new("")))?,
            name: name.to_owned(),
        })
    }
}

/// Creates the directory `rel` below `root` with all parents and opens it.
pub(crate) fn create_dirs(root: &impl AsFd, rel: &Path) -> io::Result<Arc<OwnedFd>> {
    let mut dir = rustix::fs::openat(root, ".", DIR, Mode::empty())?;
    for name in rel {
        dir = create_dir(&dir, name)?;
    }
    Ok(Arc::new(dir))
}

fn create_dir(parent: &OwnedFd, name: &OsStr) -> io::Result<OwnedFd> {
    match rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(0o777)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(rustix::fs::openat(
        parent,
        name,
        DIR | OFlags::NOFOLLOW,
        Mode::empty(),
    )?)
}
