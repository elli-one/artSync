//! Prevents two runs into the same target at the same time.

use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;

use rustix::fs::FlockOperation;
use rustix::io::Errno;

use crate::mounts::resolve;

/// Held until it is dropped (or the process ends, however that happens).
#[derive(Debug)]
pub struct TargetLock(File);

impl Drop for TargetLock {
    fn drop(&mut self) {
        // Closing the file is not enough while a process that is just being started still
        // has a copy of it.
        let _ = rustix::fs::flock(&self.0, FlockOperation::Unlock);
    }
}

impl TargetLock {
    /// `None` if another run is using the target. The lock file is in `dir`, not in the
    /// target: not every network filesystem supports locks.
    pub fn acquire(dir: &Path, target: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let mut h = DefaultHasher::new();
        resolve(target)?.hash(&mut h);
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{:016x}.lock", h.finish())))?;
        match rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(Some(Self(file))),
            Err(Errno::WOULDBLOCK) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_run_per_target() {
        let d = tempfile::tempdir().unwrap();
        let (dir, target) = (d.path().join("locks"), d.path().join("t"));
        std::os::unix::fs::symlink("t", d.path().join("link")).unwrap();
        fs::create_dir(&target).unwrap();
        let first = TargetLock::acquire(&dir, &target).unwrap();
        assert!(first.is_some());
        let link = d.path().join("link");
        assert!(TargetLock::acquire(&dir, &link).unwrap().is_none());
        assert!(TargetLock::acquire(&dir, d.path()).unwrap().is_some());
        drop(first);
        assert!(TargetLock::acquire(&dir, &target).unwrap().is_some());
    }
}
