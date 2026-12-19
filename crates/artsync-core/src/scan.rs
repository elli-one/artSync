//! Parallel scanner (see `doc/spec/04-vergleich-und-plan.md`).
//!
//! The output is sorted by `rel_path` in the ordering of [`Path`], i.e. component-wise
//! (`a`, `a/b`, `a-b`). The merge join that follows must use the same ordering.
//!
//! Approach: each directory is read, its entries are sorted by name (bytes) and
//! examined in parallel with `lstat`. Subdirectories are processed recursively and in
//! parallel (rayon work stealing); the partial results are then concatenated in sorted
//! order. This yields sorted output without sorting the complete list afterwards.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use artsync_config::SymlinkMode;
use rayon::prelude::*;
use serde::Serialize;

use crate::entry::{Entry, Kind};
use crate::filter::Filter;

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Do not enter directories on other filesystems.
    pub one_filesystem: bool,
    pub symlinks: SymlinkMode,
    /// Number of threads; `None` = rayon default (number of CPUs).
    pub threads: Option<usize>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            one_filesystem: true,
            symlinks: SymlinkMode::CopyLink,
            threads: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: root is not a directory", .0.display())]
    RootNotDir(PathBuf),
    #[error("{}: symlink loop", .0.display())]
    SymlinkLoop(PathBuf),
    #[error("could not start thread pool: {0}")]
    ThreadPool(String),
    #[error("scan cancelled")]
    Cancelled,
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
    pub stats: ScanStats,
}

/// Progress and cancellation, readable and settable from outside (GUI/CLI).
#[derive(Debug, Default)]
pub struct ScanControl {
    pub entries_seen: AtomicU64,
    pub cancel: AtomicBool,
}

struct Ctx<'a> {
    root_dev: u64,
    filter: &'a Filter,
    opts: &'a ScanOptions,
    control: &'a ScanControl,
    excluded: AtomicU64,
    other_fs: AtomicU64,
}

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
    let md = fs::metadata(root).map_err(|source| ScanError::Io {
        path: root.to_owned(),
        source,
    })?;
    if !md.is_dir() {
        return Err(ScanError::RootNotDir(root.to_owned()));
    }
    let ctx = Ctx {
        root_dev: md.dev(),
        filter,
        opts,
        control,
        excluded: AtomicU64::new(0),
        other_fs: AtomicU64::new(0),
    };
    let ancestors = vec![(md.dev(), md.ino())];
    let run = || scan_dir(&ctx, root.to_owned(), PathBuf::new(), &ancestors);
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

    let mut stats = ScanStats {
        excluded: ctx.excluded.load(Ordering::Relaxed),
        other_fs_skipped: ctx.other_fs.load(Ordering::Relaxed),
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
        stats,
    })
}

/// Returns all entries below `abs` (excluding `abs` itself), sorted.
fn scan_dir(
    ctx: &Ctx<'_>,
    abs: PathBuf,
    rel: PathBuf,
    ancestors: &[(u64, u64)],
) -> (Vec<Entry>, Vec<ScanError>) {
    if ctx.control.cancel.load(Ordering::Relaxed) {
        return (Vec::new(), Vec::new());
    }
    let mut errors = Vec::new();
    let mut names: Vec<OsString> = match fs::read_dir(&abs) {
        Ok(rd) => rd
            .filter_map(|r| match r {
                Ok(e) => Some(e.file_name()),
                Err(source) => {
                    errors.push(ScanError::Io {
                        path: abs.clone(),
                        source,
                    });
                    None
                }
            })
            .collect(),
        Err(source) => {
            errors.push(ScanError::Io { path: abs, source });
            return (Vec::new(), errors);
        }
    };
    names.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    let children: Vec<(Vec<Entry>, Vec<ScanError>)> = names
        .into_par_iter()
        .map(|name| scan_child(ctx, &abs, &rel, name, ancestors))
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
    parent_abs: &Path,
    parent_rel: &Path,
    name: OsString,
    ancestors: &[(u64, u64)],
) -> (Vec<Entry>, Vec<ScanError>) {
    let abs = parent_abs.join(&name);
    let rel = parent_rel.join(&name);
    ctx.control.entries_seen.fetch_add(1, Ordering::Relaxed);

    let lmd = match fs::symlink_metadata(&abs) {
        Ok(m) => m,
        Err(source) => {
            // Vanished between readdir and lstat: not an error, it is simply gone.
            if source.kind() == io::ErrorKind::NotFound {
                return (Vec::new(), Vec::new());
            }
            return (Vec::new(), vec![ScanError::Io { path: abs, source }]);
        }
    };

    let rel_str = rel.to_string_lossy();
    let ft = lmd.file_type();

    // Symlinks
    let (md, kind) = if ft.is_symlink() {
        match ctx.opts.symlinks {
            SymlinkMode::Skip => {
                ctx.excluded.fetch_add(1, Ordering::Relaxed);
                return (Vec::new(), Vec::new());
            }
            SymlinkMode::CopyLink => match fs::read_link(&abs) {
                Ok(target) => (lmd, Kind::Symlink { target }),
                Err(source) => return (Vec::new(), vec![ScanError::Io { path: abs, source }]),
            },
            SymlinkMode::Follow => match fs::metadata(&abs) {
                Ok(m) => {
                    let k = kind_of(&m);
                    (m, k)
                }
                Err(source) => return (Vec::new(), vec![ScanError::Io { path: abs, source }]),
            },
        }
    } else {
        let k = kind_of(&lmd);
        (lmd, k)
    };

    if kind.is_dir() {
        if !ctx.filter.dir_allowed(&rel_str) {
            ctx.excluded.fetch_add(1, Ordering::Relaxed);
            return (Vec::new(), Vec::new());
        }
        let entry = Entry::from_metadata(rel.clone(), Kind::Dir, &md);
        if ctx.opts.one_filesystem && md.dev() != ctx.root_dev {
            // Mount point: keep the directory itself, but do not enter it.
            ctx.other_fs.fetch_add(1, Ordering::Relaxed);
            return (vec![entry], Vec::new());
        }
        let id = (md.dev(), md.ino());
        if ancestors.contains(&id) {
            return (Vec::new(), vec![ScanError::SymlinkLoop(abs)]);
        }
        let mut chain = ancestors.to_vec();
        chain.push(id);
        let (mut sub, errs) = scan_dir(ctx, abs, rel, &chain);
        let mut out = Vec::with_capacity(sub.len() + 1);
        out.push(entry);
        out.append(&mut sub);
        (out, errs)
    } else {
        let size = matches!(kind, Kind::File).then(|| md.len());
        if !ctx.filter.file_allowed(&rel_str, size) {
            ctx.excluded.fetch_add(1, Ordering::Relaxed);
            return (Vec::new(), Vec::new());
        }
        (vec![Entry::from_metadata(rel, kind, &md)], Vec::new())
    }
}

fn kind_of(md: &fs::Metadata) -> Kind {
    let ft = md.file_type();
    if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artsync_config::{FilterOptions, FilterSyntax};
    use std::os::unix::fs::symlink;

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
