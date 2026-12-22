//! Comparison of the contents of files, for `compare.method = "hash"` and
//! `behaviour.verify`.
//!
//! Both files are read completely and compared directly. As neither of them has a stored
//! hash, calculating one would mean the same reading, but no certainty, and no early end at
//! the first difference.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;
use std::sync::atomic::Ordering;

use rayon::prelude::*;
use rustix::fs::{Mode, OFlags};

use crate::compare::{DiffItem, DiffKind, DiffReasons, Hold, SkipReason};
use crate::entry::Kind;
use crate::names::show;
use crate::scan::ScanControl;
use crate::storage::ScanSetup;
use crate::target_fs::open_root;

/// Read at once from each file. Large, because the head of a hard disk may have to move
/// between two of them.
const BLOCK: usize = 4 << 20;
/// More files at the same time do not make any storage faster.
const MOST_THREADS: usize = 8;

#[derive(Debug)]
pub(crate) enum ReadError {
    Cancelled,
    First(io::Error),
    Second(io::Error),
}

/// Are the contents the same? `at_once`: read from both at the same time, for different
/// devices. `go_on` is asked before each block, `count` is told how much was compared.
pub(crate) fn same(
    a: &File,
    b: &File,
    at_once: bool,
    go_on: &dyn Fn() -> bool,
    count: &dyn Fn(u64),
) -> Result<bool, ReadError> {
    let len = |f: &File| f.metadata().map(|m| m.len());
    let len_a = len(a).map_err(ReadError::First)?;
    if len_a != len(b).map_err(ReadError::Second)? {
        return Ok(false);
    }
    // One byte more, to notice at once if a file has grown.
    let size = usize::try_from(len_a.saturating_add(1)).map_or(BLOCK, |l| l.min(BLOCK));
    let (mut buf_a, mut buf_b) = (vec![0; size], vec![0; size]);
    let mut pos = 0;
    loop {
        if !go_on() {
            return Err(ReadError::Cancelled);
        }
        let mut read_a = || fill(a, &mut buf_a, pos);
        let mut read_b = || fill(b, &mut buf_b, pos);
        let (n, m) = if at_once && size > 64 << 10 {
            rayon::join(read_a, read_b)
        } else {
            (read_a(), read_b())
        };
        let (n, m) = (n.map_err(ReadError::First)?, m.map_err(ReadError::Second)?);
        if buf_a[..n] != buf_b[..m] {
            return Ok(false);
        }
        count(n as u64);
        if n < size {
            return Ok(true);
        }
        pos += n as u64;
    }
}

/// Reads until the buffer is full or the file ends.
fn fill(f: &File, buf: &mut [u8], pos: u64) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read_at(&mut buf[n..], pos + n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn open(root: &OwnedFd, rel: &Path, follow: bool) -> io::Result<File> {
    // `NONBLOCK`: do not hang if the file has become a FIFO meanwhile.
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if !follow {
        flags |= OFlags::NOFOLLOW;
    }
    let f = File::from(rustix::fs::openat(root, rel, flags, Mode::empty())?);
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("no longer a regular file"));
    }
    // Only a hint.
    let _ = rustix::fs::fadvise(&f, 0, None, rustix::fs::Advice::Sequential);
    Ok(f)
}

/// Files that could not be read, as text for [`crate::Plan::errors`].
#[derive(Debug, Default)]
pub(crate) struct Unreadable {
    pub source: Vec<String>,
    pub target: Vec<String>,
}

pub(crate) struct Sides<'a> {
    pub source: &'a Path,
    pub target: &'a Path,
    /// Symlinks in the source stand for what they point to.
    pub follow: bool,
    /// The times are to be the same, too.
    pub times: bool,
}

/// Reads all files that have the same size on both sides and corrects their differences.
/// `None` if cancelled.
pub(crate) fn compare_contents(
    items: &mut [DiffItem<'_>],
    sides: &Sides<'_>,
    setup: &ScanSetup,
    control: &ScanControl,
) -> io::Result<Option<Unreadable>> {
    let mut files: Vec<_> = items
        .iter_mut()
        .filter_map(|i| {
            let (s, d) = (i.src?, i.dst?);
            let is_candidate = i.hold.is_none()
                && s.kind == Kind::File
                && d.kind == Kind::File
                && s.size == d.size;
            is_candidate.then_some((i, s, d))
        })
        .collect();
    if files.is_empty() {
        return Ok(Some(Unreadable::default()));
    }
    let (source, target) = (open_root(sides.source)?, open_root(sides.target)?);
    let total = files.iter().map(|(_, s, _)| s.size).sum();
    control.bytes_to_compare.store(total, Ordering::Relaxed);
    let go_on = || !control.cancel.load(Ordering::Relaxed);
    let threads = setup.source.threads.min(setup.target.threads);
    let threads = threads.clamp(1, MOST_THREADS);
    let pool = rayon::ThreadPoolBuilder::new()
        // A single file at a time is read from both sides at once.
        .num_threads(threads.max(2))
        .build()
        .map_err(io::Error::other)?;
    let check = |s: &Path, d: &Path, size: u64| {
        if !go_on() {
            return Err(ReadError::Cancelled);
        }
        let a = open(&source, s, sides.follow).map_err(ReadError::First)?;
        let b = open(&target, d, false).map_err(ReadError::Second)?;
        let id = |f: &File| f.metadata().map(|m| (m.dev(), m.ino()));
        // A link in the target may lead back to the source.
        if matches!((id(&a), id(&b)), (Ok(a), Ok(b)) if a == b) || size == 0 {
            return Ok(true);
        }
        let counted = std::cell::Cell::new(0);
        let count = |n| {
            counted.set(counted.get() + n);
            control.bytes_compared.fetch_add(n, Ordering::Relaxed);
        };
        let r = same(&a, &b, !setup.one_after_the_other, &go_on, &count);
        // The rest after a difference does not have to be read.
        count(size.saturating_sub(counted.get()));
        r
    };
    let results: Vec<_> = if threads == 1 {
        let one =
            |(_, s, d): &(_, &crate::Entry, &crate::Entry)| check(&s.rel_path, &d.rel_path, s.size);
        pool.install(|| files.iter().map(one).collect())
    } else {
        pool.install(|| {
            files
                .par_iter()
                .with_max_len(1)
                .map(|(_, s, d)| check(&s.rel_path, &d.rel_path, s.size))
                .collect()
        })
    };
    let mut errors = Unreadable::default();
    for ((item, s, _), result) in files.iter_mut().zip(results) {
        let mut reasons = match item.diff {
            DiffKind::Differs(r) => r,
            _ => DiffReasons::empty(),
        };
        let path = show(&s.rel_path);
        match result {
            Ok(true) => {
                let time = reasons.contains(DiffReasons::MTIME);
                reasons.remove(DiffReasons::MTIME);
                reasons.set(DiffReasons::TIME, time && sides.times);
            }
            Ok(false) => reasons |= DiffReasons::CONTENTS,
            Err(ReadError::Cancelled) => return Ok(None),
            Err(ReadError::First(e)) => {
                errors.source.push(format!("source: {path}: {e}"));
                item.hold = Some(Hold::Skip(SkipReason::SourceUnreadable));
            }
            // Whatever is in it, it is not a good copy.
            Err(ReadError::Second(e)) => {
                errors.target.push(format!("target: {path}: {e}"));
                reasons |= DiffReasons::CONTENTS;
            }
        }
        item.diff = if reasons.is_empty() {
            DiffKind::Equal
        } else {
            DiffKind::Differs(reasons)
        };
    }
    Ok(Some(errors))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_are_found_anywhere() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, data: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            File::open(p).unwrap()
        };
        let check = |a: &File, b: &File| {
            let r = [false, true].map(|at_once| same(a, b, at_once, &|| true, &|_| {}).unwrap());
            assert_eq!(r[0], r[1]);
            r[0]
        };
        for len in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK] {
            let mut data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let a = file("a", &data);
            assert!(check(&a, &file("b", &data)), "{len}");
            for pos in [0, len / 2, len.saturating_sub(1)] {
                if let Some(x) = data.get_mut(pos) {
                    *x ^= 1;
                    assert!(!check(&a, &file("c", &data)), "{len} {pos}");
                    data[pos] ^= 1;
                }
            }
            data.push(0);
            assert!(!check(&a, &file("d", &data)), "{len}");
        }
        let a = file("a", b"x");
        let r = same(&a, &a, false, &|| false, &|_| {});
        assert!(matches!(r, Err(ReadError::Cancelled)));
    }
}
