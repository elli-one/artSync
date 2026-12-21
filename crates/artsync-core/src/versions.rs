//! Keeps deleted and overwritten entries in a version directory (`delete.mode =
//! "versioned"`): `<version_dir>/<date and time of the run>/<path>`.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use artsync_config::{DeleteMode, Job};
use jiff::civil::DateTime;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

use crate::exec::{CopyData, During, Fail, set_mtime, size};
use crate::plan::Plan;
use crate::target_fs::{Place, create_dirs, open_root, proc_path};

const STAMP: &str = "%Y-%m-%d_%H%M%S";
const STAMP_LEN: usize = "2026-12-21_153000".len();

pub(crate) struct Versions {
    enabled: bool,
    keep_days: u32,
    /// Contains one directory per run. Relative to the target or absolute.
    dir: PathBuf,
    /// The directory of this run.
    stamp: String,
    now: DateTime,
    run_dir: OnceLock<Arc<OwnedFd>>,
}

impl Versions {
    pub fn new(plan: &Plan, job: &Job, started: &jiff::Timestamp) -> Self {
        let now = started
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .datetime();
        let mut dir = job.delete.version_dir.clone();
        if dir.is_absolute() {
            // Several jobs may use the same directory, but with different retention times.
            dir.push(plan.job_id.replace('/', "_"));
        }
        // Seconds are not unique, and nothing may be overwritten.
        let id = started.subsec_nanosecond().unsigned_abs();
        Self {
            enabled: job.delete.mode == DeleteMode::Versioned,
            keep_days: job.delete.keep_days,
            dir,
            stamp: format!("{}-{id:09}", now.strftime(STAMP)),
            now,
            run_dir: OnceLock::new(),
        }
    }

    /// Where the entries of this run are kept, if versioning is enabled.
    pub fn path(&self, target: &Path) -> Option<PathBuf> {
        // Joining an absolute path replaces the target.
        self.enabled
            .then(|| target.join(&self.dir).join(&self.stamp))
    }

    /// Created when it is needed for the first time.
    fn run_dir(&self, root: &OwnedFd) -> io::Result<Arc<OwnedFd>> {
        if let Some(fd) = self.run_dir.get() {
            return Ok(Arc::clone(fd));
        }
        let fd = if self.dir.is_absolute() {
            std::fs::create_dir_all(&self.dir)?;
            create_dirs(&open_root(&self.dir)?, Path::new(&self.stamp))?
        } else {
            create_dirs(root, &self.dir.join(&self.stamp))?
        };
        Ok(Arc::clone(self.run_dir.get_or_init(|| fd)))
    }

    pub fn create_dir(&self, root: &OwnedFd, rel: &Path) -> Result<Arc<OwnedFd>, Fail> {
        self.run_dir(root)
            .and_then(|d| create_dirs(&*d, rel))
            .during("creating the version directory")
    }

    fn place(&self, root: &OwnedFd, rel: &Path) -> Result<Place, Fail> {
        Ok(Place {
            dir: self.create_dir(root, rel.parent().unwrap_or(Path::new("")))?,
            name: rel.file_name().unwrap_or_default().to_owned(),
        })
    }

    /// Moves an entry (not a directory) to the versions.
    pub fn take(&self, run: &impl CopyData, from: &Place, rel: &Path) -> Result<(), Fail> {
        let to = self.place(run.root(), rel)?;
        match from.rename_to(&to) {
            Err(e) if Errno::from_io_error(&e) == Some(Errno::XDEV) => {
                copy(run, from, &to)?;
                from.unlink().during("deleting")
            }
            r => r.during("moving to the version directory"),
        }
    }

    /// Keeps the current contents, while the entry stays until it is replaced.
    pub fn keep_copy(&self, run: &impl CopyData, from: &Place, rel: &Path) -> Result<(), Fail> {
        let to = self.place(run.root(), rel)?;
        // The new version replaces the name, not the contents.
        match rustix::fs::linkat(&from.dir, &from.name, &to.dir, &to.name, AtFlags::empty()) {
            Ok(()) => Ok(()),
            Err(Errno::XDEV) => copy(run, from, &to),
            // No hard links, e.g. on exFAT.
            Err(_) => from
                .rename_to(&to)
                .during("moving to the version directory"),
        }
    }

    pub fn sync(&self) -> io::Result<()> {
        match self.run_dir.get() {
            Some(d) => Ok(rustix::fs::syncfs(d)?),
            None => Ok(()),
        }
    }

    /// Removes the directories of runs older than `keep_days` (0 = keep all).
    pub fn clean_up(&self, root: &OwnedFd, removed: &dyn Fn(&Path)) -> io::Result<()> {
        if !self.enabled || self.keep_days == 0 {
            return Ok(());
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        // An absolute path is not affected by `root`.
        let dir = match rustix::fs::openat(root, &self.dir, flags, Mode::empty()) {
            Err(Errno::NOENT) => return Ok(()),
            r => r?,
        };
        for e in std::fs::read_dir(proc_path(&dir, ""))? {
            let e = e?;
            if e.file_type()?.is_dir() && self.is_expired(&e.file_name().to_string_lossy()) {
                std::fs::remove_dir_all(proc_path(&dir, e.file_name()))?;
                removed(Path::new(&e.file_name()));
            }
        }
        Ok(())
    }

    /// Only names that artsync itself assigns are ever considered.
    fn is_expired(&self, name: &str) -> bool {
        let Some((stamp, id)) = name.split_at_checked(STAMP_LEN) else {
            return false;
        };
        let ours = id
            .strip_prefix('-')
            .is_some_and(|i| i.len() == 9 && i.bytes().all(|b| b.is_ascii_digit()));
        ours && DateTime::strptime(STAMP, stamp).is_ok_and(|t| {
            t.checked_add(jiff::Span::new().days(self.keep_days))
                .is_ok_and(|end| end < self.now)
        })
    }
}

/// Copies an entry to a version directory on another filesystem.
fn copy(run: &impl CopyData, from: &Place, to: &Place) -> Result<(), Fail> {
    let st = from.stat().during("reading the target")?;
    let what = "copying to the version directory";
    match FileType::from_raw_mode(st.st_mode) {
        FileType::RegularFile => {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let src =
                rustix::fs::openat(&from.dir, &from.name, flags, Mode::empty()).during(what)?;
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            let mode = Mode::from_raw_mode(st.st_mode) | Mode::RUSR | Mode::WUSR;
            let dst = rustix::fs::openat(&to.dir, &to.name, flags, mode).during(what)?;
            let r = run
                .copy(
                    &File::from(src),
                    &File::from(dst.try_clone().during(what)?),
                    &st,
                )
                .and_then(|n| {
                    if n == size(&st) {
                        // The original is deleted next.
                        rustix::fs::fsync(&dst).during(what)
                    } else {
                        Err(Fail::Other("could not be copied completely".into()))
                    }
                });
            if let Err(e) = r {
                let _ = to.unlink();
                return Err(e);
            }
        }
        FileType::Symlink => {
            let target = rustix::fs::readlinkat(&from.dir, &from.name, Vec::new()).during(what)?;
            rustix::fs::symlinkat(target, &to.dir, &to.name).during(what)?;
        }
        _ => {
            return Err(Fail::Other(
                "special files cannot be moved to another filesystem".into(),
            ));
        }
    }
    let _ = set_mtime(to, &st);
    Ok(())
}
