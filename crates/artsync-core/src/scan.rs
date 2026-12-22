//! Parallel scanner (see `doc/spec/04-vergleich-und-plan.md`).
//!
//! The output is sorted by `rel_path` in the ordering of [`Path`], i.e. component-wise
//! (`a`, `a/b`, `a-b`). The merge join that follows must use the same ordering.
//!
//! Approach: each directory is opened (`openat` relative to its parent, `O_NOFOLLOW`),
//! its entries are read and sorted by name (bytes) and examined in parallel with
//! `statx` relative to the directory handle. Subdirectories are processed recursively
//! and in parallel (rayon work stealing); the partial results are then concatenated in
//! sorted order. This yields sorted output without sorting the complete list afterwards.
//!
//! Working relative to directory handles avoids resolving the full path for every
//! entry, which matters on deep trees and on network filesystems. With
//! [`ScanOptions::cached_metadata`] the attributes that SMB/NFS already delivered with
//! the directory listing are used instead of asking the server again for every entry.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use artsync_config::SymlinkMode;
use rayon::prelude::*;
use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, Statx, StatxFlags};
use serde::Serialize;

use crate::entry::{Entry, Kind};
use crate::filter::{FileRejection, Filter};
use crate::format::human_bytes;
use crate::names::show;

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Do not enter directories on other filesystems.
    pub one_filesystem: bool,
    pub symlinks: SymlinkMode,
    /// Number of threads; `None` = rayon default (number of CPUs).
    pub threads: Option<usize>,
    /// Use attributes cached by the kernel instead of revalidating them with the
    /// server (`AT_STATX_DONT_SYNC`). Much faster on SMB/NFS; values may be a few
    /// seconds old. No effect on local filesystems.
    pub cached_metadata: bool,
    /// Paths relative to the root that are never scanned, regardless of the filter
    /// (e.g. the version directory in the target).
    pub reserved: Vec<PathBuf>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            one_filesystem: true,
            symlinks: SymlinkMode::CopyLink,
            threads: None,
            cached_metadata: false,
            reserved: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("{}: {source}", show(path))]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: root is not a directory", show(.0))]
    RootNotDir(PathBuf),
    #[error("{}: symlink loop", show(.0))]
    SymlinkLoop(PathBuf),
    #[error("could not start thread pool: {0}")]
    ThreadPool(String),
    #[error("scan cancelled")]
    Cancelled,
}

impl ScanError {
    fn io(path: PathBuf, err: impl Into<io::Error>) -> Self {
        Self::Io {
            path,
            source: err.into(),
        }
    }

    /// The absolute path the error refers to.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Io { path, .. } | Self::RootNotDir(path) | Self::SymlinkLoop(path) => Some(path),
            Self::ThreadPool(_) | Self::Cancelled => None,
        }
    }
}

/// An entry that exists but was left out of the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excluded {
    pub rel_path: PathBuf,
    pub reason: ExcludeReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcludeReason {
    /// Matches an exclude pattern (for directories: including everything below).
    Pattern,
    /// Outside of the size limits.
    Size,
    /// Matches no include pattern.
    NotIncluded,
    /// Symlink with `SymlinkMode::Skip`.
    Symlink,
    /// Listed in `ScanOptions::reserved`.
    Reserved,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanStats {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub others: u64,
    pub bytes: u64,
    /// Excluded by filters (an excluded directory counts once).
    pub excluded: u64,
    /// Directories not entered because of `one_filesystem`.
    pub other_fs_skipped: u64,
    pub errors: u64,
    #[serde(serialize_with = "ser_duration_ms")]
    pub duration: Duration,
}

fn ser_duration_ms<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u128(d.as_millis())
}

impl ScanStats {
    pub fn entries(&self) -> u64 {
        self.files + self.dirs + self.symlinks + self.others
    }
}

#[derive(Debug)]
pub struct ScanResult {
    pub root: PathBuf,
    /// Sorted by `rel_path` (component-wise).
    pub entries: Vec<Entry>,
    /// Entries that could not be read; the scan continues regardless.
    pub errors: Vec<ScanError>,
    /// Entries left out by filters and options; an excluded directory is listed once.
    /// The comparison needs them: what exists but was not looked at must neither be
    /// overwritten nor deleted. In no particular order.
    pub excluded: Vec<Excluded>,
    /// Directories listed in `entries` but not entered because of `one_filesystem`.
    pub other_fs: Vec<PathBuf>,
    /// Temporary files of interrupted runs (see [`crate::exec`]); not part of `entries`.
    pub temp_files: Vec<PathBuf>,
    pub stats: ScanStats,
}

impl ScanResult {
    /// The result for a root that does not exist.
    pub fn empty(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            entries: Vec::new(),
            errors: Vec::new(),
            excluded: Vec::new(),
            other_fs: Vec::new(),
            temp_files: Vec::new(),
            stats: ScanStats::default(),
        }
    }
}

/// Progress and cancellation, readable and settable from outside (GUI/CLI).
#[derive(Debug, Default)]
pub struct ScanControl {
    pub entries_seen: AtomicU64,
    /// Set when the contents of files are compared after the scan.
    pub bytes_to_compare: AtomicU64,
    pub bytes_compared: AtomicU64,
    pub cancel: Arc<AtomicBool>,
}

impl ScanControl {
    /// What is being done, e.g. "120 entries".
    pub fn describe(&self) -> String {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let total = get(&self.bytes_to_compare);
        if total > 0 {
            let done = human_bytes(get(&self.bytes_compared));
            format!("contents: {done} of {}", human_bytes(total))
        } else {
            format!("{} entries", get(&self.entries_seen))
        }
    }
}

struct Ctx<'a> {
    root: &'a Path,
    root_dev: u64,
    filter: &'a Filter,
    opts: &'a ScanOptions,
    control: &'a ScanControl,
    stat_flags: AtFlags,
    excluded: Mutex<Vec<Excluded>>,
    other_fs: Mutex<Vec<PathBuf>>,
    temp_files: Mutex<Vec<PathBuf>>,
}

impl Ctx<'_> {
    fn exclude(&self, rel_path: PathBuf, reason: ExcludeReason) {
        self.excluded
            .lock()
            .expect("no panic while holding the lock")
            .push(Excluded { rel_path, reason });
    }

    fn abs(&self, rel: &Path) -> PathBuf {
        self.root.join(rel)
    }
}

const TEMP_PREFIX: &str = ".artsync-tmp-";

/// Name of the temporary file a new version is written to before it is renamed.
pub(crate) fn temp_name(id: u64) -> String {
    format!("{TEMP_PREFIX}{id:016x}")
}

pub(crate) fn is_temp_name(name: &OsStr) -> bool {
    name.as_bytes()
        .strip_prefix(TEMP_PREFIX.as_bytes())
        .is_some_and(|id| {
            id.len() == 16 && id.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

const STATX_MASK: StatxFlags = StatxFlags::TYPE
    .union(StatxFlags::MODE)
    .union(StatxFlags::NLINK)
    .union(StatxFlags::UID)
    .union(StatxFlags::GID)
    .union(StatxFlags::MTIME)
    .union(StatxFlags::INO)
    .union(StatxFlags::SIZE);

/// Scans `root` completely. Errors on individual entries end up in `ScanResult::errors`.
pub fn scan(root: &Path, filter: &Filter, opts: &ScanOptions) -> Result<ScanResult, ScanError> {
    scan_with_control(root, filter, opts, &ScanControl::default())
}

pub fn scan_with_control(
    root: &Path,
    filter: &Filter,
    opts: &ScanOptions,
    control: &ScanControl,
) -> Result<ScanResult, ScanError> {
    let started = Instant::now();
    raise_fd_limit();

    // The root itself may be reached through a symlink.
    let st = rustix::fs::statx(CWD, root, AtFlags::empty(), STATX_MASK)
        .map_err(|e| ScanError::io(root.to_owned(), e))?;
    if FileType::from_raw_mode(st.stx_mode.into()) != FileType::Directory {
        return Err(ScanError::RootNotDir(root.to_owned()));
    }
    let root_fd = open_dir(CWD, root, true).map_err(|e| ScanError::io(root.to_owned(), e))?;

    let mut stat_flags = AtFlags::SYMLINK_NOFOLLOW;
    if opts.cached_metadata {
        stat_flags |= AtFlags::STATX_DONT_SYNC;
    }
    let ctx = Ctx {
        root,
        root_dev: dev_of(&st),
        filter,
        opts,
        control,
        stat_flags,
        excluded: Mutex::default(),
        other_fs: Mutex::default(),
        temp_files: Mutex::default(),
    };
    let ancestors = vec![(dev_of(&st), st.stx_ino)];
    let run = || scan_dir(&ctx, root_fd, PathBuf::new(), &ancestors);
    let (entries, errors) = match opts.threads {
        Some(n) => rayon::ThreadPoolBuilder::new()
            .num_threads(n.max(1))
            .build()
            .map_err(|e| ScanError::ThreadPool(e.to_string()))?
            .install(run),
        None => run(),
    };
    if control.cancel.load(Ordering::Relaxed) {
        return Err(ScanError::Cancelled);
    }

    let excluded = ctx.excluded.into_inner().expect("scan threads are done");
    let other_fs = ctx.other_fs.into_inner().expect("scan threads are done");
    let temp_files = ctx.temp_files.into_inner().expect("scan threads are done");
    let mut stats = ScanStats {
        excluded: excluded.len() as u64,
        other_fs_skipped: other_fs.len() as u64,
        errors: errors.len() as u64,
        ..ScanStats::default()
    };
    for e in &entries {
        match e.kind {
            Kind::File => {
                stats.files += 1;
                stats.bytes += e.size;
            }
            Kind::Dir => stats.dirs += 1,
            Kind::Symlink { .. } => stats.symlinks += 1,
            Kind::Other => stats.others += 1,
        }
    }
    stats.duration = started.elapsed();
    Ok(ScanResult {
        root: root.to_owned(),
        entries,
        errors,
        excluded,
        other_fs,
        temp_files,
        stats,
    })
}

/// Returns all entries below the directory `fd` (excluding the directory itself), sorted.
/// `fd` stays open while the subtree is processed, because children are opened relative
/// to it.
fn scan_dir(
    ctx: &Ctx<'_>,
    fd: OwnedFd,
    rel: PathBuf,
    ancestors: &[(u64, u64)],
) -> (Vec<Entry>, Vec<ScanError>) {
    if ctx.control.cancel.load(Ordering::Relaxed) {
        return (Vec::new(), Vec::new());
    }
    let mut errors = Vec::new();
    let mut names: Vec<OsString> = Vec::new();
    match Dir::read_from(&fd) {
        Ok(mut dir) => {
            while let Some(item) = dir.read() {
                match item {
                    Ok(e) => {
                        let name = e.file_name().to_bytes();
                        if name != b"." && name != b".." {
                            names.push(OsStr::from_bytes(name).to_owned());
                        }
                    }
                    Err(e) => {
                        errors.push(ScanError::io(ctx.abs(&rel), e));
                        break;
                    }
                }
            }
        }
        Err(e) => {
            errors.push(ScanError::io(ctx.abs(&rel), e));
            return (Vec::new(), errors);
        }
    }
    names.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    let children: Vec<(Vec<Entry>, Vec<ScanError>)> = names
        .into_par_iter()
        .map(|name| scan_child(ctx, &fd, &rel, name, ancestors))
        .collect();

    let total: usize = children.iter().map(|(e, _)| e.len()).sum();
    let mut entries = Vec::with_capacity(total);
    for (mut e, mut err) in children {
        entries.append(&mut e);
        errors.append(&mut err);
    }
    (entries, errors)
}

/// One child entry, plus its subtree for directories.
fn scan_child(
    ctx: &Ctx<'_>,
    parent: &OwnedFd,
    parent_rel: &Path,
    name: OsString,
    ancestors: &[(u64, u64)],
) -> (Vec<Entry>, Vec<ScanError>) {
    let rel = parent_rel.join(&name);
    ctx.control.entries_seen.fetch_add(1, Ordering::Relaxed);

    let lst = match rustix::fs::statx(parent, name.as_os_str(), ctx.stat_flags, STATX_MASK) {
        Ok(st) => st,
        // Vanished between readdir and statx: not an error, it is simply gone.
        Err(rustix::io::Errno::NOENT) => return (Vec::new(), Vec::new()),
        Err(e) => return (Vec::new(), vec![ScanError::io(ctx.abs(&rel), e)]),
    };
    if is_temp_name(&name) && matches!(file_type(&lst), FileType::RegularFile | FileType::Symlink) {
        ctx.temp_files
            .lock()
            .expect("no panic while holding the lock")
            .push(rel);
        return (Vec::new(), Vec::new());
    }
    if ctx.opts.reserved.contains(&rel) {
        ctx.exclude(rel, ExcludeReason::Reserved);
        return (Vec::new(), Vec::new());
    }
    let rel_str = rel.to_string_lossy();

    let (st, kind, follow) = if file_type(&lst) == FileType::Symlink {
        match ctx.opts.symlinks {
            SymlinkMode::Skip => {
                drop(rel_str);
                ctx.exclude(rel, ExcludeReason::Symlink);
                return (Vec::new(), Vec::new());
            }
            SymlinkMode::CopyLink => {
                match rustix::fs::readlinkat(parent, name.as_os_str(), Vec::new()) {
                    Ok(target) => {
                        let target = PathBuf::from(OsStr::from_bytes(target.to_bytes()));
                        (lst, Kind::Symlink { target }, false)
                    }
                    Err(e) => return (Vec::new(), vec![ScanError::io(ctx.abs(&rel), e)]),
                }
            }
            SymlinkMode::Follow => {
                let flags = ctx.stat_flags & !AtFlags::SYMLINK_NOFOLLOW;
                match rustix::fs::statx(parent, name.as_os_str(), flags, STATX_MASK) {
                    Ok(st) => {
                        let k = kind_of(&st);
                        (st, k, true)
                    }
                    Err(e) => return (Vec::new(), vec![ScanError::io(ctx.abs(&rel), e)]),
                }
            }
        }
    } else {
        let k = kind_of(&lst);
        (lst, k, false)
    };

    if kind.is_dir() {
        if !ctx.filter.dir_allowed(&rel_str) {
            drop(rel_str);
            ctx.exclude(rel, ExcludeReason::Pattern);
            return (Vec::new(), Vec::new());
        }
        let entry = Entry::from_statx(rel.clone(), Kind::Dir, &st);
        if ctx.opts.one_filesystem && dev_of(&st) != ctx.root_dev {
            // Mount point: keep the directory itself, but do not enter it.
            ctx.other_fs
                .lock()
                .expect("no panic while holding the lock")
                .push(rel.clone());
            return (vec![entry], Vec::new());
        }
        let id = (dev_of(&st), st.stx_ino);
        if ancestors.contains(&id) {
            return (Vec::new(), vec![ScanError::SymlinkLoop(ctx.abs(&rel))]);
        }
        let fd = match open_dir(parent, name.as_os_str(), follow) {
            Ok(fd) => fd,
            Err(e) => return (vec![entry], vec![ScanError::io(ctx.abs(&rel), e)]),
        };
        let mut chain = ancestors.to_vec();
        chain.push(id);
        let (mut sub, errs) = scan_dir(ctx, fd, rel, &chain);
        let mut out = Vec::with_capacity(sub.len() + 1);
        out.push(entry);
        out.append(&mut sub);
        (out, errs)
    } else {
        let size = matches!(kind, Kind::File).then_some(st.stx_size);
        if let Err(why) = ctx.filter.check_file(&rel_str, size) {
            drop(rel_str);
            let reason = match why {
                FileRejection::Pattern => ExcludeReason::Pattern,
                FileRejection::Size => ExcludeReason::Size,
                FileRejection::NotIncluded => ExcludeReason::NotIncluded,
            };
            ctx.exclude(rel, reason);
            return (Vec::new(), Vec::new());
        }
        (vec![Entry::from_statx(rel, kind, &st)], Vec::new())
    }
}

/// A single entry below `root`, as a scan with `SymlinkMode::CopyLink` returns it.
pub(crate) fn stat_entry(root: &OwnedFd, rel: &Path) -> io::Result<Option<Entry>> {
    use rustix::io::Errno;
    let st = match rustix::fs::statx(root, rel, AtFlags::SYMLINK_NOFOLLOW, STATX_MASK) {
        Err(Errno::NOENT | Errno::NOTDIR) => return Ok(None),
        r => r?,
    };
    let kind = if file_type(&st) == FileType::Symlink {
        let target = rustix::fs::readlinkat(root, rel, Vec::new())?;
        Kind::Symlink {
            target: OsStr::from_bytes(target.to_bytes()).into(),
        }
    } else {
        kind_of(&st)
    };
    Ok(Some(Entry::from_statx(rel.to_owned(), kind, &st)))
}

/// Opens a directory relative to `dirfd`. Without `follow`, a symlink in place of the
/// directory is refused (`O_NOFOLLOW`), so a directory swapped for a link during the
/// scan cannot redirect it.
fn open_dir<P: rustix::path::Arg, Fd: std::os::fd::AsFd>(
    dirfd: Fd,
    path: P,
    follow: bool,
) -> rustix::io::Result<OwnedFd> {
    let mut flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    if !follow {
        flags |= OFlags::NOFOLLOW;
    }
    rustix::fs::openat(dirfd, path, flags, Mode::empty())
}

fn file_type(st: &Statx) -> FileType {
    FileType::from_raw_mode(st.stx_mode.into())
}

fn kind_of(st: &Statx) -> Kind {
    match file_type(st) {
        FileType::Directory => Kind::Dir,
        FileType::RegularFile => Kind::File,
        _ => Kind::Other,
    }
}

fn dev_of(st: &Statx) -> u64 {
    rustix::fs::makedev(st.stx_dev_major, st.stx_dev_minor)
}

/// Every directory being processed keeps a handle open. Raise the soft limit for open
/// files to the hard limit so deep, wide trees with many threads do not hit `EMFILE`.
fn raise_fd_limit() {
    use rustix::process::{Resource, getrlimit, setrlimit};
    let mut lim = getrlimit(Resource::Nofile);
    if lim.current < lim.maximum {
        lim.current = lim.maximum;
        let _ = setrlimit(Resource::Nofile, lim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artsync_config::{FilterOptions, FilterSyntax};
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for dir in ["a", "a/b", "a-b", "node_modules/x", "z"] {
            fs::create_dir_all(r.join(dir)).unwrap();
        }
        for (f, content) in [
            ("a/1.txt", "1"),
            ("a/b/2.txt", "22"),
            ("a-b/3.txt", "333"),
            ("node_modules/x/4.js", "4444"),
            ("z/main.obj", "x"),
            ("top.txt", "t"),
        ] {
            fs::write(r.join(f), content).unwrap();
        }
        symlink("a/1.txt", r.join("link")).unwrap();
        d
    }

    fn rels(r: &ScanResult) -> Vec<String> {
        r.entries
            .iter()
            .map(|e| e.rel_path.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn sorted_componentwise_and_complete() {
        let d = tree();
        let r = scan(d.path(), &Filter::all(), &ScanOptions::default()).unwrap();
        assert_eq!(
            rels(&r),
            [
                "a",
                "a/1.txt",
                "a/b",
                "a/b/2.txt",
                "a-b",
                "a-b/3.txt",
                "link",
                "node_modules",
                "node_modules/x",
                "node_modules/x/4.js",
                "top.txt",
                "z",
                "z/main.obj",
            ]
        );
        assert!(r.entries.windows(2).all(|w| w[0].rel_path < w[1].rel_path));
        assert_eq!(r.stats.files, 6);
        assert_eq!(r.stats.dirs, 6);
        assert_eq!(r.stats.symlinks, 1);
        assert_eq!(r.stats.bytes, 1 + 2 + 3 + 4 + 1 + 1);
        assert!(r.errors.is_empty());
    }

    #[test]
    fn filter_skips_directories_and_files() {
        let d = tree();
        let f = Filter::new(&FilterOptions {
            syntax: FilterSyntax::Ffs,
            exclude: vec!["*/node_modules".into(), "*.obj".into()],
            ..FilterOptions::default()
        })
        .unwrap();
        let r = scan(d.path(), &f, &ScanOptions::default()).unwrap();
        let names = rels(&r);
        assert!(!names.iter().any(|n| n.starts_with("node_modules")));
        assert!(!names.contains(&"z/main.obj".to_string()));
        assert!(names.contains(&"z".to_string()));
        assert_eq!(r.stats.excluded, 2);
    }

    #[test]
    fn symlink_modes() {
        let d = tree();
        let skip = ScanOptions {
            symlinks: SymlinkMode::Skip,
            ..ScanOptions::default()
        };
        let r = scan(d.path(), &Filter::all(), &skip).unwrap();
        assert!(!rels(&r).contains(&"link".to_string()));

        let r = scan(d.path(), &Filter::all(), &ScanOptions::default()).unwrap();
        let link = r
            .entries
            .iter()
            .find(|e| e.rel_path == Path::new("link"))
            .unwrap();
        assert_eq!(
            link.kind,
            Kind::Symlink {
                target: "a/1.txt".into()
            }
        );

        let follow = ScanOptions {
            symlinks: SymlinkMode::Follow,
            ..ScanOptions::default()
        };
        let r = scan(d.path(), &Filter::all(), &follow).unwrap();
        let link = r
            .entries
            .iter()
            .find(|e| e.rel_path == Path::new("link"))
            .unwrap();
        assert_eq!(link.kind, Kind::File);
        assert_eq!(link.size, 1);
    }

    #[test]
    fn follow_detects_loops() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("a")).unwrap();
        symlink("..", d.path().join("a/up")).unwrap();
        let follow = ScanOptions {
            symlinks: SymlinkMode::Follow,
            ..ScanOptions::default()
        };
        let r = scan(d.path(), &Filter::all(), &follow).unwrap();
        assert_eq!(r.errors.len(), 1);
        assert!(matches!(r.errors[0], ScanError::SymlinkLoop(_)));
    }

    #[test]
    fn single_thread_gives_same_result() {
        let d = tree();
        let a = scan(d.path(), &Filter::all(), &ScanOptions::default()).unwrap();
        let one = ScanOptions {
            threads: Some(1),
            ..ScanOptions::default()
        };
        let b = scan(d.path(), &Filter::all(), &one).unwrap();
        assert_eq!(a.entries, b.entries);
    }

    #[test]
    fn cached_metadata_gives_same_result_locally() {
        let d = tree();
        let a = scan(d.path(), &Filter::all(), &ScanOptions::default()).unwrap();
        let cached = ScanOptions {
            cached_metadata: true,
            ..ScanOptions::default()
        };
        let b = scan(d.path(), &Filter::all(), &cached).unwrap();
        assert_eq!(a.entries, b.entries);
    }

    #[test]
    fn root_may_be_a_symlink_to_a_directory() {
        let d = tree();
        let outer = tempfile::tempdir().unwrap();
        let link = outer.path().join("root-link");
        symlink(d.path(), &link).unwrap();
        let r = scan(&link, &Filter::all(), &ScanOptions::default()).unwrap();
        assert_eq!(r.stats.files, 6);
    }

    #[test]
    fn root_must_be_dir() {
        let d = tree();
        let r = scan(
            &d.path().join("top.txt"),
            &Filter::all(),
            &ScanOptions::default(),
        );
        assert!(matches!(r, Err(ScanError::RootNotDir(_))));
        let r = scan(
            &d.path().join("missing"),
            &Filter::all(),
            &ScanOptions::default(),
        );
        assert!(matches!(r, Err(ScanError::Io { .. })));
    }

    #[test]
    fn unreadable_dir_is_reported_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        // Permissions do not apply to root, so the test would be meaningless.
        if running_as_root() {
            return;
        }
        let d = tree();
        let locked = d.path().join("a/b");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let r = scan(d.path(), &Filter::all(), &ScanOptions::default()).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(r.errors.len(), 1);
        assert!(rels(&r).contains(&"a/b".to_string()));
        assert!(rels(&r).contains(&"top.txt".to_string()));
    }

    fn running_as_root() -> bool {
        fs::metadata("/proc/self")
            .map(|m| m.uid() == 0)
            .unwrap_or(false)
    }
}
