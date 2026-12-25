//! Executes a plan (see `doc/spec/05-ausfuehrung-und-sicherheit.md`).
//!
//! - A file is written to a temporary file next to its destination and then renamed, so
//!   the destination has either the old or the new contents, never something in between.
//! - An error concerns only its entry, but if anything could not be copied, surplus
//!   entries are not deleted in this run.
//! - A full or vanished target and a cancellation stop the run at once. What has been done
//!   up to then stays valid; the next run does the rest.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use artsync_config::{
    CompareMethod, DeleteMode, FsyncMode, Job, OnTargetFull, OwnerMode, SlowTarget, SymlinkMode,
};
use rustix::fs::{AtFlags, Gid, Mode, OFlags, Stat, Timespec, Timestamps, UTIME_OMIT, Uid};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use crate::compare::{DiffKind, DiffReasons, SkipReason};
use crate::contents::{self, ReadError};
use crate::entry::Kind;
use crate::format::human_bytes;
use crate::mounts::{Mounts, resolve};
use crate::names::show;
use crate::plan::{Action, Plan, PlanItem, PlanSummary, dir_id};
use crate::safety::{Allow, blockers};
use crate::scan::temp_name;
use crate::target_fs::{Dirs, Place, Unlocked, open_root, proc_path};
use crate::throttle::Detector;
use crate::versions::Versions;
use crate::xattr::{self, XattrSelection};

/// Progress and cancellation, readable and settable from outside.
#[derive(Debug, Default)]
pub struct RunControl {
    /// Stops the run; a file that is being copied is discarded.
    pub cancel: Arc<AtomicBool>,
    /// The run waits while this is set. The executor sets it itself if the target is full
    /// and `attended` is set.
    pub pause: AtomicBool,
    /// Somebody is there who can end a pause. Otherwise, a full target aborts the run.
    pub attended: bool,
    /// The run is waiting for a slow target (`behaviour.slow_target`).
    pub target_busy: AtomicBool,
    /// A copy is being compared with the source (`behaviour.verify`).
    pub verifying: AtomicBool,
    /// All entries are done; the run waits until the device has written everything.
    pub syncing: AtomicBool,
    pub items_done: AtomicU64,
    pub bytes_done: AtomicU64,
    /// The entry that was started last.
    pub current: Mutex<PathBuf>,
}

/// Reported while the run is in progress, possibly from several threads.
#[derive(Debug)]
pub enum Event<'a> {
    /// The action of the item was carried out.
    Done(&'a PlanItem),
    /// A surplus entry was kept because of errors or conflicts.
    Postponed(&'a PlanItem),
    Failed(&'a Problem),
    Warning(&'a Problem),
    Paused(&'a PauseReason),
    Resumed,
    /// Something worth knowing that is not a problem.
    Note(&'a str),
    /// Deleted and overwritten entries are moved to this directory.
    VersionsIn(&'a Path),
    /// The leftover of an interrupted run was removed.
    TempRemoved(&'a Path),
    /// The versions of an old run were removed; the name of their directory.
    VersionsExpired(&'a Path),
}

/// Something that went wrong with an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// Relative to source and target; empty if the run as a whole is concerned.
    #[serde(serialize_with = "crate::entry::ser_path")]
    pub rel_path: PathBuf,
    pub message: String,
    /// What was to be done, if the whole action failed.
    pub action: Option<Action>,
    /// Error number of the system.
    pub errno: Option<i32>,
}

impl Problem {
    pub fn new(rel_path: &Path, message: String) -> Self {
        Self {
            rel_path: rel_path.to_owned(),
            message,
            action: None,
            errno: None,
        }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.rel_path.as_os_str().is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", show(&self.rel_path), self.message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PauseReason {
    User,
    /// Sizes in bytes; `needed` is the entry that did not fit.
    TargetFull {
        needed: u64,
        available: u64,
    },
}

impl std::fmt::Display for PauseReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User => f.write_str("paused by the user"),
            Self::TargetFull { needed, available } => write!(
                f,
                "the target is full: {} available, the next file has {}",
                human_bytes(*available),
                human_bytes(*needed)
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbortReason {
    Cancelled,
    TargetFull,
    TargetLost(String),
    SourceLost(String),
}

impl std::fmt::Display for AbortReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled by the user"),
            Self::TargetFull => f.write_str("the target is full"),
            Self::TargetLost(e) => write!(f, "the target is no longer accessible: {e}"),
            Self::SourceLost(e) => write!(f, "the source is no longer accessible: {e}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Success,
    /// Done, but something should be looked at.
    Warnings,
    /// At least one entry could not be processed.
    Failed,
    Aborted,
}

impl std::fmt::Display for RunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Success => "success",
            Self::Warnings => "warnings",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub started: jiff::Timestamp,
    pub duration: Duration,
    /// How much of `duration` the run was paused.
    pub paused: Duration,
    /// How much of `duration` the run waited for a slow target.
    pub waited: Duration,
    /// What was actually done.
    pub done: PlanSummary,
    /// Entries that could not be processed, including those that could not be scanned.
    pub failures: Vec<Problem>,
    pub warnings: Vec<Problem>,
    /// Entries that were not processed, because they need a decision by the user.
    pub conflicts: u64,
    /// Surplus entries that were kept because of failures or conflicts.
    pub deletions_postponed: u64,
    /// Copies that were read again from the target and are the same as the source.
    #[serde(default)]
    pub verified: u64,
    /// The owner of some entries could not be set (`owner = if_possible`).
    pub owner_skipped: bool,
    pub aborted: Option<AbortReason>,
}

impl Report {
    pub fn status(&self) -> RunStatus {
        if self.aborted.is_some() {
            RunStatus::Aborted
        } else if !self.failures.is_empty() || self.conflicts > 0 {
            RunStatus::Failed
        } else if !self.warnings.is_empty() {
            RunStatus::Warnings
        } else {
            RunStatus::Success
        }
    }
}

/// The run did not start; nothing was changed.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("{}", .0.join("\n"))]
    Refused(Vec<String>),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Why an item could not be processed.
#[derive(Debug)]
pub(crate) enum Fail {
    Cancelled,
    Io(&'static str, io::Error),
    Other(String),
}

impl Fail {
    pub(crate) fn errno(&self) -> Option<Errno> {
        match self {
            Self::Io(_, e) => Errno::from_io_error(e),
            _ => None,
        }
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::Io(what, e) => write!(f, "{what}: {e}"),
            Self::Other(m) => f.write_str(m),
        }
    }
}

/// Adds what was being done to an I/O error.
pub(crate) trait During<T> {
    fn during(self, what: &'static str) -> Result<T, Fail>;
}

impl<T, E: Into<io::Error>> During<T> for Result<T, E> {
    fn during(self, what: &'static str) -> Result<T, Fail> {
        self.map_err(|e| Fail::Io(what, e.into()))
    }
}

/// Executes the plan. Refuses if a safety rule is violated that `allow` does not cover, or
/// if source or target are no longer the directories that were scanned.
pub fn execute(
    plan: &Plan,
    job: &Job,
    allow: &Allow,
    control: &RunControl,
    on_event: &(dyn Fn(Event<'_>) + Sync),
) -> Result<Report, RunError> {
    let started = jiff::Timestamp::now();
    let clock = Instant::now();
    let (src_root, root) = open_roots(plan, job, allow)?;
    let run = Run {
        plan,
        job,
        control,
        on_event,
        follow: job.behaviour.symlinks == SymlinkMode::Follow,
        versions: Versions::new(plan, job, &started),
        src_root,
        root,
        unlocked: Unlocked::default(),
        created: Mutex::default(),
        way_clear: Mutex::default(),
        next_id: AtomicU64::new(random_id()),
        copy_failures: AtomicU64::new(0),
        not_copied: Mutex::default(),
        links_refused: AtomicBool::new(false),
        source_checked: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        unwritten: AtomicU64::new(0),
        pause: Mutex::default(),
        slow: Mutex::new(Slow {
            mode: plan.write_mode.mode,
            detector: Detector::default(),
            unsynced: 0,
            waited: Duration::ZERO,
        }),
        state: Mutex::new(State::default()),
    };
    for e in &plan.errors {
        let p = Problem::new(Path::new(""), e.clone());
        // An unreadable directory in the target does not make the copy incomplete.
        if e.starts_with("source:") {
            run.state().failures.push(p);
        } else {
            run.state().warnings.push(p);
        }
    }
    if let [first, ..] = plan.deviations.as_slice() {
        let n = plan.deviations.len();
        run.warn(
            Path::new(""),
            format!(
                "{n} entries in the target were changed by something else since the last run, \
                 e.g. {} (listed in the .jsonl log)",
                show(first)
            ),
        );
    }
    run.all();
    let s = run.state.into_inner().expect("all threads are done");
    let paused = run.pause.into_inner().expect("all threads are done").total;
    let waited = run.slow.into_inner().expect("all threads are done").waited;
    Ok(Report {
        started,
        duration: clock.elapsed(),
        paused,
        waited,
        done: s.done,
        failures: s.failures,
        warnings: s.warnings,
        conflicts: plan.summary.conflict.count,
        deletions_postponed: s.postponed,
        verified: s.verified,
        owner_skipped: s.owner_skipped,
        aborted: s.aborted,
    })
}

/// Checks the safety rules and opens source and target.
fn open_roots(plan: &Plan, job: &Job, allow: &Allow) -> Result<(OwnedFd, OwnedFd), RunError> {
    let mut problems = blockers(plan, allow);
    if job.delete.mode == DeleteMode::Versioned && job.delete.version_dir.is_absolute() {
        let dir = &job.delete.version_dir;
        let missing = resolve(dir)
            .ok()
            .and_then(|p| Mounts::read().missing_mount(&p));
        if let Some(point) = missing {
            problems.push(format!(
                "the version directory {} is not mounted (expected at or below {})",
                dir.display(),
                point.display()
            ));
        }
    }
    let Some(roots) = plan.roots else {
        problems.push("the plan was not created from the directories of the job".into());
        return Err(RunError::Refused(problems));
    };
    if plan.source != job.source || plan.target != job.target {
        problems.push("the plan belongs to another job".into());
    }
    if !problems.is_empty() {
        return Err(RunError::Refused(problems));
    }

    let io = |path: &Path| {
        let path = path.to_owned();
        move |source| RunError::Io { path, source }
    };
    let changed = |what: &str| {
        RunError::Refused(vec![format!(
            "the {what} is not the directory that was scanned; was something mounted or unmounted?"
        )])
    };
    let id = |fd: &OwnedFd| rustix::fs::fstat(fd).map(|s| (s.st_dev, s.st_ino));
    let src = open_root(&plan.source).map_err(io(&plan.source))?;
    if id(&src).map_err(|e| io(&plan.source)(e.into()))? != roots.source {
        return Err(changed("source"));
    }
    if roots.target.is_none() {
        // Checked before anything is created.
        let existing = crate::target::closest_existing(&plan.target).map_err(io(&plan.target))?;
        if dir_id(&existing).map_err(io(&existing))?.0 != roots.target_dev {
            return Err(changed("target"));
        }
        // The target may be a link to a directory that does not exist yet.
        let target = resolve(&plan.target).map_err(io(&plan.target))?;
        std::fs::create_dir_all(target).map_err(io(&plan.target))?;
    }
    let dst = open_root(&plan.target).map_err(io(&plan.target))?;
    let found = id(&dst).map_err(|e| io(&plan.target)(e.into()))?;
    if found.0 != roots.target_dev || roots.target.is_some_and(|t| t != found) {
        return Err(changed("target"));
    }
    Ok((src, dst))
}

/// Start value for the names of temporary files.
fn random_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

#[derive(Default)]
struct State {
    done: PlanSummary,
    failures: Vec<Problem>,
    warnings: Vec<Problem>,
    postponed: u64,
    verified: u64,
    owner_skipped: bool,
    aborted: Option<AbortReason>,
}

#[derive(Default)]
struct Pause {
    since: Option<Instant>,
    total: Duration,
    /// Set if the target is full.
    full: Option<PauseReason>,
}

/// Writing to a slow target; only used by one thread at a time.
struct Slow {
    mode: SlowTarget,
    detector: Detector,
    /// Bytes of small files that may not be on the device yet.
    unsynced: u64,
    waited: Duration,
}

struct Run<'a> {
    plan: &'a Plan,
    job: &'a Job,
    control: &'a RunControl,
    on_event: &'a (dyn Fn(Event<'_>) + Sync),
    follow: bool,
    versions: Versions,
    src_root: OwnedFd,
    root: OwnedFd,
    unlocked: Unlocked,
    /// Directories that still need their final permissions.
    created: Mutex<BTreeSet<PathBuf>>,
    /// Can the entry be copied that others have to make way for?
    way_clear: Mutex<HashMap<PathBuf, bool>>,
    next_id: AtomicU64,
    /// Entries of the source that did not make it to the target.
    copy_failures: AtomicU64,
    /// Files that were to be copied, but were not.
    not_copied: Mutex<BTreeSet<PathBuf>>,
    links_refused: AtomicBool,
    source_checked: AtomicBool,
    stop: AtomicBool,
    /// Bytes copied since the device was last waited for.
    unwritten: AtomicU64,
    pause: Mutex<Pause>,
    slow: Mutex<Slow>,
    state: Mutex<State>,
}

/// Copied per call; a cancellation takes effect in between.
const CHUNK: usize = 16 << 20;
/// For filesystems that cannot copy within the kernel.
const BUFFER: usize = 1 << 20;
/// Without `behaviour.slow_target`: what may wait to be written. The system would allow many
/// GiB, which are "copied" quickly, and then the end of the run takes minutes.
const MAX_UNWRITTEN: u64 = 256 << 20;

impl Run<'_> {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no panic while holding the lock")
    }

    fn pause(&self) -> MutexGuard<'_, Pause> {
        self.pause.lock().expect("no panic while holding the lock")
    }

    /// Waits as long as the run is paused, and returns whether it is to go on.
    fn go_on(&self) -> bool {
        while self.control.pause.load(Ordering::Relaxed) && !self.stopped() {
            let mut p = self.pause();
            if p.since.is_none() {
                p.since = Some(Instant::now());
                let reason = p.full.clone().unwrap_or(PauseReason::User);
                (self.on_event)(Event::Paused(&reason));
            }
            drop(p);
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut p = self.pause();
        if let Some(since) = p.since.take() {
            p.total += since.elapsed();
            if !self.stopped() {
                p.full = None;
                // Much may have happened meanwhile.
                self.source_checked.store(false, Ordering::Relaxed);
                (self.on_event)(Event::Resumed);
            }
        }
        !self.stopped()
    }

    /// The target is full. Returns whether to try again.
    fn wait_for_space(&self, item: &PlanItem) -> bool {
        if !self.control.attended
            || self.job.behaviour.on_target_full != OnTargetFull::Pause
            || self.stopped()
        {
            return false;
        }
        let available =
            rustix::fs::fstatvfs(&self.root).map_or(0, |s| s.f_bavail.saturating_mul(s.f_frsize));
        {
            let mut p = self.pause();
            // If another thread has already reported a pause, this is a part of it. Pausing
            // again could come just after the user continued, and nobody would notice.
            if p.since.is_none() {
                p.full = Some(PauseReason::TargetFull {
                    needed: item.bytes,
                    available,
                });
                self.control.pause.store(true, Ordering::Relaxed);
            }
        }
        self.go_on()
    }

    fn is_slow(&self) -> bool {
        self.plan.write_mode.mode != SlowTarget::Off
    }

    fn slow(&self) -> MutexGuard<'_, Slow> {
        self.slow.lock().expect("no panic while holding the lock")
    }

    fn block_size(&self) -> u64 {
        u64::from(self.job.behaviour.slow_block_mib) << 20
    }

    /// Waits until a block of a file is on the device, and longer if that is exhausted.
    fn flush_block(&self, dst: &File, bytes: u64) -> Result<(), Fail> {
        let clock = Instant::now();
        rustix::fs::fdatasync(dst).during("writing to the device")?;
        let mut s = self.slow();
        let Some(c) = s.detector.block(bytes, clock.elapsed()) else {
            return Ok(());
        };
        let rate = |r: f64| format!("{}/s", human_bytes(r as u64));
        if s.mode == SlowTarget::Bounded {
            if self.plan.write_mode.automatic && s.detector.looks_like_smr() {
                s.mode = SlowTarget::Smr;
                (self.on_event)(Event::Note(&format!(
                    "the target dropped from {} to {}, as disks with SMR do; from now on, \
                     artsync waits when that happens. To make this permanent, set \
                     behaviour.slow_target to \"smr\"",
                    rate(c.best),
                    rate(c.now)
                )));
            } else {
                return Ok(());
            }
        }
        if !s.detector.should_wait() {
            if s.detector.gave_up() {
                (self.on_event)(Event::Note(
                    "waiting does not make the target faster; the run continues without",
                ));
            }
            return Ok(());
        }
        let time = Duration::from_secs(self.job.behaviour.slow_pause_s.into());
        (self.on_event)(Event::Note(&format!(
            "target busy ({} instead of {}), waiting {} s",
            rate(c.now),
            rate(c.best),
            time.as_secs()
        )));
        drop(s);
        let clock = Instant::now();
        self.control.target_busy.store(true, Ordering::Relaxed);
        self.wait(time);
        self.control.target_busy.store(false, Ordering::Relaxed);
        self.slow().waited += clock.elapsed();
        Ok(())
    }

    /// Small files are written together: waiting for each would take much longer.
    fn flush_rest(&self, bytes: u64) -> Result<(), Fail> {
        let mut s = self.slow();
        s.unsynced += bytes;
        if s.unsynced >= self.block_size() {
            s.unsynced = 0;
            rustix::fs::syncfs(&self.root).during("writing to the device")?;
        }
        Ok(())
    }

    /// Waits for the device from time to time, so that the progress is that of the device.
    fn limit_unwritten(&self, bytes: u64) {
        if self.job.behaviour.fsync == FsyncMode::Off {
            return;
        }
        let before = self.unwritten.fetch_add(bytes, Ordering::Relaxed);
        if before + bytes >= MAX_UNWRITTEN {
            self.unwritten.store(0, Ordering::Relaxed);
            // The system reports an error only once, and it may concern any file.
            let r = rustix::fs::syncfs(&self.root).map_err(io::Error::from);
            if r.is_err() {
                // Nothing surplus is deleted then.
                self.copy_failures.fetch_add(1, Ordering::Relaxed);
            }
            self.written(r);
        }
    }

    fn written(&self, r: io::Result<()>) {
        if let Err(e) = r {
            self.failed(
                Path::new(""),
                format!("writing to the device: {e}; files copied in this run may be incomplete"),
            );
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.control.cancel.load(Ordering::Relaxed)
    }

    fn abort(&self, reason: AbortReason) {
        self.stop.store(true, Ordering::Relaxed);
        // Giving up while the target is full is not merely a wish of the user.
        let reason = if reason == AbortReason::Cancelled && self.pause().full.is_some() {
            AbortReason::TargetFull
        } else {
            reason
        };
        self.state().aborted.get_or_insert(reason);
    }

    fn warn(&self, rel: &Path, message: String) {
        let p = Problem::new(rel, message);
        (self.on_event)(Event::Warning(&p));
        self.state().warnings.push(p);
    }

    fn failed(&self, rel: &Path, message: String) {
        self.record_failure(Problem::new(rel, message));
    }

    fn record_failure(&self, p: Problem) {
        (self.on_event)(Event::Failed(&p));
        self.state().failures.push(p);
    }

    fn succeeded(&self, item: &PlanItem) {
        (self.on_event)(Event::Done(item));
        self.state().done.add(item);
        self.control.items_done.fetch_add(1, Ordering::Relaxed);
    }

    fn dirs(&self) -> Dirs<'_> {
        let unlock = self.plan.info.unix_permissions.then_some(&self.unlocked);
        Dirs::new(&self.root, self.job.behaviour.one_filesystem, unlock)
    }

    fn all(&self) {
        if let Some(dir) = self.versions.path(&self.plan.target) {
            (self.on_event)(Event::VersionsIn(&dir));
        }
        let mut dirs = self.dirs();
        for rel in &self.plan.temp_files {
            match dirs.place(rel).and_then(|p| p.unlink()) {
                Ok(()) => (self.on_event)(Event::TempRemoved(rel)),
                Err(e) => {
                    self.warn(rel, format!("removing the leftover temporary file: {e}"));
                }
            }
        }
        let is_file = |i: &PlanItem| {
            i.kind == Kind::File && matches!(i.action, Action::CopyNew | Action::Overwrite)
        };
        let is_dir_end = |i: &PlanItem| {
            i.kind.is_dir() && matches!(i.action, Action::UpdateMeta | Action::SetDirTimes)
        };
        // Metadata of directories comes last in the plan.
        let end = self
            .plan
            .items
            .iter()
            .position(is_dir_end)
            .unwrap_or(self.plan.items.len());
        let (changes, dir_ends) = self.plan.items.split_at(end);
        for group in changes.chunk_by(|a, b| is_file(a) && is_file(b)) {
            if !self.go_on() {
                break;
            }
            // Directories may be created, renamed or removed between the groups.
            if is_file(&group[0]) {
                self.copy_files(group);
            } else {
                self.item(&group[0], &mut dirs);
            }
        }
        self.finish_dirs(dir_ends);
        self.relock();
        if self.control.cancel.load(Ordering::Relaxed) {
            self.abort(AbortReason::Cancelled);
        }
        self.sync();
        if !self.stopped()
            && let Err(e) = self.versions.clean_up(&self.root, &|name| {
                (self.on_event)(Event::VersionsExpired(name));
            })
        {
            self.warn(Path::new(""), format!("removing old versions: {e}"));
        }
    }

    fn copy_files(&self, items: &[PlanItem]) {
        let threads = if self.is_slow() {
            1
        } else {
            (self.job.behaviour.parallel_copies as usize)
                .min(items.len())
                .max(1)
        };
        let next = AtomicUsize::new(0);
        let work = || {
            let mut dirs = self.dirs();
            while self.go_on()
                && let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed))
            {
                self.item(item, &mut dirs);
            }
        };
        if threads == 1 {
            work();
            return;
        }
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(work);
            }
        });
    }

    /// Processes one item and records the result.
    fn item(&self, item: &PlanItem, dirs: &mut Dirs<'_>) {
        self.control
            .current
            .lock()
            .expect("no panic while holding the lock")
            .clone_from(&item.rel_path);
        let mut tries_left = match item.action {
            Action::CopyNew | Action::Overwrite | Action::HardLink => self.job.behaviour.retry,
            _ => 0,
        };
        let result = loop {
            let before = self.control.bytes_done.load(Ordering::Relaxed);
            match self.execute_item(item, dirs) {
                Err(e) if is_full(&e) && self.wait_for_space(item) => {
                    self.control.bytes_done.store(before, Ordering::Relaxed);
                }
                Err(e) if tries_left > 0 && !self.is_fatal(&e) => {
                    tries_left -= 1;
                    // Approximate with parallel copies; only used for the display.
                    self.control.bytes_done.store(before, Ordering::Relaxed);
                    self.wait(Duration::from_secs(self.job.behaviour.retry_delay_s.into()));
                }
                r => break r,
            }
        };
        match result {
            Ok(true) => self.succeeded(item),
            Ok(false) => {}
            Err(e) => self.handle(item, &e),
        }
    }

    fn wait(&self, time: Duration) {
        let end = Instant::now() + time;
        while !self.stopped() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100).min(time));
        }
    }

    fn is_fatal(&self, e: &Fail) -> bool {
        matches!(e, Fail::Cancelled)
            || matches!(e.errno(), Some(Errno::NOSPC | Errno::DQUOT | Errno::ROFS))
    }

    fn handle(&self, item: &PlanItem, e: &Fail) {
        match e.errno() {
            _ if matches!(e, Fail::Cancelled) => return self.abort(AbortReason::Cancelled),
            Some(Errno::NOSPC | Errno::DQUOT) => return self.abort(AbortReason::TargetFull),
            Some(Errno::ROFS) => return self.abort(AbortReason::TargetLost(e.to_string())),
            _ => {}
        }
        if !item.is_surplus_deletion() && item.action != Action::UpdateMeta {
            self.copy_failures.fetch_add(1, Ordering::Relaxed);
            self.not_copied
                .lock()
                .expect("no panic while holding the lock")
                .insert(item.rel_path.clone());
        }
        self.record_failure(Problem {
            action: Some(item.action.clone()),
            errno: e.errno().map(Errno::raw_os_error),
            ..Problem::new(&item.rel_path, e.to_string())
        });
        // One bad file, or is the whole device gone?
        if let Err(e) = rustix::fs::fstatvfs(&self.root) {
            self.abort(AbortReason::TargetLost(e.to_string()));
        } else if let Err(e) = rustix::fs::fstatvfs(&self.src_root) {
            self.abort(AbortReason::SourceLost(e.to_string()));
        }
    }

    /// Returns whether anything was done.
    fn execute_item(&self, item: &PlanItem, dirs: &mut Dirs<'_>) -> Result<bool, Fail> {
        let rel = &item.rel_path;
        match &item.action {
            Action::RenameCase => {
                let from = item.rename_from.as_deref().unwrap_or(rel);
                let r = self.rename_case(from, rel, dirs);
                dirs.forget();
                r?;
            }
            Action::CreateDir => {
                let mode = if self.job.metadata.mode {
                    Mode::from_raw_mode(self.src_stat(rel)?.st_mode) | Mode::RWXU
                } else {
                    Mode::from_raw_mode(0o777)
                };
                let p = dirs.place(rel).during("opening the parent directory")?;
                rustix::fs::mkdirat(&p.dir, &p.name, mode).during("creating the directory")?;
                dirs.forget();
                self.created
                    .lock()
                    .expect("no panic while holding the lock")
                    .insert(rel.clone());
            }
            Action::CopyNew | Action::Overwrite => match &item.kind {
                Kind::Symlink { target } => self.create_link(item, target, dirs)?,
                _ => self.copy_file(item, dirs)?,
            },
            Action::HardLink => return self.hard_link(item, dirs),
            Action::UpdateMeta => {
                let st = self.src_stat(rel)?;
                let p = dirs.place(rel).during("opening the parent directory")?;
                self.set_metadata(&p, rel, &st)?;
                if matches!(item.diff, DiffKind::Differs(r) if r.contains(DiffReasons::TIME)) {
                    set_mtime(&p, &st).during("setting the time")?;
                }
            }
            Action::DeleteFile | Action::DeleteDir => {
                let r = self.delete(item, dirs);
                if item.action == Action::DeleteDir {
                    dirs.forget();
                }
                return r;
            }
            // `SetDirTimes` is handled in `finish_dirs`.
            Action::SetDirTimes | Action::Skip(_) | Action::Conflict(_) => return Ok(false),
        }
        Ok(true)
    }

    fn src_flags(&self) -> AtFlags {
        if self.follow {
            AtFlags::empty()
        } else {
            AtFlags::SYMLINK_NOFOLLOW
        }
    }

    fn src_stat(&self, rel: &Path) -> Result<Stat, Fail> {
        rustix::fs::statat(&self.src_root, rel, self.src_flags()).during("reading the source")
    }

    fn open_source(&self, rel: &Path) -> Result<(File, Stat), Fail> {
        // `NONBLOCK`: do not hang if the file has become a FIFO meanwhile.
        let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
        if !self.follow {
            flags |= OFlags::NOFOLLOW;
        }
        let fd = rustix::fs::openat(&self.src_root, rel, flags, Mode::empty())
            .during("opening the source")?;
        let st = rustix::fs::fstat(&fd).during("reading the source")?;
        if !rustix::fs::FileType::from_raw_mode(st.st_mode).is_file() {
            return Err(Fail::Other("no longer a regular file in the source".into()));
        }
        Ok((File::from(fd), st))
    }

    fn temp(&self, place: &Place) -> Temp {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        Temp(Some(place.sibling(temp_name(id))))
    }

    fn copy_file(&self, item: &PlanItem, dirs: &mut Dirs<'_>) -> Result<(), Fail> {
        let rel = &item.rel_path;
        let (src, before) = self.open_source(rel)?;
        let place = dirs.place(rel).during("opening the parent directory")?;
        let old = self.old_entry(item, &place)?;

        let temp = self.temp(&place);
        let keep_mode = self.job.metadata.mode && self.plan.info.unix_permissions;
        // Not readable by others before the final permissions are set.
        let mode = Mode::from_raw_mode(if keep_mode { 0o600 } else { 0o666 });
        let dst = temp.create(mode).during("creating the temporary file")?;
        let copied = self.copy_data(&src, &dst, &before, self.is_slow())?;
        let after = rustix::fs::fstat(&src).during("reading the source")?;
        let id = |s: &Stat| (s.st_size, s.st_mtime, s.st_mtime_nsec);
        let mut changed = id(&before) != id(&after) || copied != size(&before);
        let verify = self.job.behaviour.verify && !changed;

        if verify || self.job.behaviour.fsync == FsyncMode::PerFile || self.flush_early(copied) {
            rustix::fs::fsync(&dst).during("writing to the device")?;
        }
        drop(dst);
        if verify && !self.is_good_copy(&src, temp.place())? {
            let now = rustix::fs::fstat(&src).during("reading the source")?;
            changed = id(&before) != id(&now);
            if !changed {
                return Err(Fail::Other(
                    "the copy in the target is not the same as the source; it was discarded".into(),
                ));
            }
        }
        if let Some(old) = &old
            && !keep_mode
            && self.plan.info.unix_permissions
        {
            let mode = Mode::from_raw_mode(old.st_mode);
            let t = temp.place();
            rustix::fs::chmodat(&t.dir, &t.name, mode, AtFlags::empty())
                .during("keeping the permissions")?;
        }
        self.set_metadata(temp.place(), rel, &before)?;
        self.replace(old.is_some(), temp, &place, item)?;
        // After closing and renaming: some network filesystems change the time then.
        if self.job.metadata.times || self.job.compare.method == CompareMethod::SizeMtime {
            let mut time = before;
            if changed {
                // The contents may be inconsistent. With a wrong time, the file is copied
                // again in the next run even if the change was within the tolerance.
                time.st_mtime -= 36 * 3600 + 1800;
            }
            if let Err(e) = set_mtime(&place, &time) {
                self.warn(rel, format!("setting the time: {e}"));
            }
        }
        if changed {
            self.warn(
                rel,
                "changed while it was copied; it will be copied again in the next run".into(),
            );
        }
        Ok(())
    }

    /// Reads a copy that was just written from the device and compares it with the source.
    fn is_good_copy(&self, src: &File, copy: &Place) -> Result<bool, Fail> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let copy = rustix::fs::openat(&copy.dir, &copy.name, flags, Mode::empty())
            .during("reading the copy")?;
        #[cfg(test)]
        tests::damage(&copy);
        // Otherwise, the memory would be compared and not what is on the device.
        rustix::fs::fadvise(&copy, 0, None, rustix::fs::Advice::DontNeed)
            .during("reading the copy")?;
        self.control.verifying.store(true, Ordering::Relaxed);
        let r = contents::same(src, &File::from(copy), false, &|| self.go_on(), &|_| {});
        self.control.verifying.store(false, Ordering::Relaxed);
        match r {
            Ok(same) => {
                self.state().verified += u64::from(same);
                Ok(same)
            }
            Err(ReadError::Cancelled) => Err(Fail::Cancelled),
            Err(ReadError::First(e)) => Err(e).during("reading the source"),
            Err(ReadError::Second(e)) => Err(e).during("reading the copy"),
        }
    }

    /// On network filesystems, write errors only show up when the data is sent. For small
    /// files, waiting for the server each time would take much longer than copying them;
    /// `sync` reports their errors at the end.
    fn flush_early(&self, bytes: u64) -> bool {
        self.job.behaviour.fsync != FsyncMode::Off
            && bytes >= 8 << 20
            && ["nfs", "cifs", "smb"]
                .iter()
                .any(|t| self.plan.info.fs_type.starts_with(t))
    }

    /// The entry that is to be replaced. If the target no longer is as planned, nothing
    /// is overwritten.
    fn old_entry(&self, item: &PlanItem, place: &Place) -> Result<Option<Stat>, Fail> {
        match place.stat() {
            Ok(st) if item.replaces_entry() => Ok(Some(st)),
            Ok(_) => Err(Fail::Other(
                "something with this name appeared in the target after planning".into(),
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).during("reading the target"),
        }
    }

    /// Puts the finished temporary entry in its place.
    fn replace(
        &self,
        exists: bool,
        temp: Temp,
        place: &Place,
        item: &PlanItem,
    ) -> Result<(), Fail> {
        if exists
            && item.diff != DiffKind::Differs(DiffReasons::HARD_LINK)
            && self.job.delete.mode == DeleteMode::Versioned
            && self.job.delete.version_overwritten
        {
            self.versions.keep_copy(self, place, &item.rel_path)?;
        }
        temp.rename_to(place).during("renaming the temporary file")
    }

    /// Gives the file `link_to` another name. If that is not possible, the entry is copied
    /// like any other file.
    fn hard_link(&self, item: &PlanItem, dirs: &mut Dirs<'_>) -> Result<bool, Fail> {
        let rel = &item.rel_path;
        let first = item.link_to.as_deref().unwrap_or(rel);
        let failed = |p: &Path| {
            let set = self.not_copied.lock();
            set.expect("no panic while holding the lock").contains(p)
        };
        if failed(first) {
            return Err(Fail::Other(format!(
                "it is linked to {}, which could not be copied",
                show(first)
            )));
        }
        // Still the same file in the source, and is it what the target contains?
        let (a, b) = (self.src_stat(rel)?, self.src_stat(first)?);
        let from = dirs.place(first).during("opening the parent directory")?;
        let there = from.stat().during("reading the target")?;
        let is_copy = (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
            && rustix::fs::FileType::from_raw_mode(there.st_mode).is_file()
            && size(&there) == size(&a);
        if is_copy {
            let place = dirs.place(rel).during("opening the parent directory")?;
            let old = self.old_entry(item, &place)?;
            if old.is_some_and(|o| (o.st_dev, o.st_ino) == (there.st_dev, there.st_ino)) {
                return Ok(true);
            }
            let temp = self.temp(&place);
            let t = temp.place();
            match rustix::fs::linkat(&from.dir, &from.name, &t.dir, &t.name, AtFlags::empty()) {
                Ok(()) => {
                    self.replace(old.is_some(), temp, &place, item)?;
                    return Ok(true);
                }
                // Not supported, not permitted, too many links or another filesystem.
                Err(
                    e @ (Errno::PERM
                    | Errno::OPNOTSUPP
                    | Errno::NOSYS
                    | Errno::INVAL
                    | Errno::MLINK
                    | Errno::XDEV),
                ) => {
                    if !self.links_refused.swap(true, Ordering::Relaxed) {
                        self.warn(
                            rel,
                            format!(
                                "creating a hard link: {e}; this and similar files are \
                                 separate copies in the target"
                            ),
                        );
                    }
                    if item.diff == DiffKind::Differs(DiffReasons::HARD_LINK) {
                        // The copy that is already there is up to date.
                        return Ok(false);
                    }
                }
                Err(e) => return Err(e).during("creating the hard link"),
            }
        }
        self.copy_file(item, dirs)?;
        Ok(true)
    }

    fn create_link(&self, item: &PlanItem, target: &Path, dirs: &mut Dirs<'_>) -> Result<(), Fail> {
        let rel = &item.rel_path;
        let st = self.src_stat(rel)?;
        let place = dirs.place(rel).during("opening the parent directory")?;
        let old = self.old_entry(item, &place)?;
        let temp = self.temp(&place);
        let t = temp.place();
        rustix::fs::symlinkat(target, &t.dir, &t.name).during("creating the link")?;
        self.set_metadata(t, rel, &st)?;
        // Not every filesystem stores times of links, and they are not compared.
        let _ = set_mtime(t, &st);
        self.replace(old.is_some(), temp, &place, item)
    }

    /// Owner, permissions and extended attributes. Problems are only warnings, because the
    /// contents are more important; except for the owner with `owner = always`.
    fn set_metadata(&self, place: &Place, rel: &Path, st: &Stat) -> Result<(), Fail> {
        let m = &self.job.metadata;
        let info = &self.plan.info;
        // First: changing the owner may clear bits of the permissions.
        if m.owner == OwnerMode::Always
            || (m.owner == OwnerMode::IfPossible && info.unix_permissions)
        {
            self.set_owner(place, rel, st)?;
        }
        if rustix::fs::FileType::from_raw_mode(st.st_mode).is_symlink() {
            return Ok(());
        }
        if m.mode && info.unix_permissions {
            let mode = Mode::from_raw_mode(st.st_mode);
            if let Err(e) = rustix::fs::chmodat(&place.dir, &place.name, mode, AtFlags::empty()) {
                self.warn(rel, format!("setting the permissions: {e}"));
            }
        }
        let sel = XattrSelection {
            user: m.xattr && info.xattrs,
            acl: m.acl && info.xattrs,
        };
        if sel.any() {
            let from = proc_path(&self.src_root, rel);
            if let Err(e) = xattr::copy(&from, self.follow, &place.proc_path(), sel) {
                self.warn(rel, format!("copying the extended attributes: {e}"));
            }
        }
        Ok(())
    }

    fn set_owner(&self, place: &Place, rel: &Path, st: &Stat) -> Result<(), Fail> {
        let now = place.stat().during("reading the target")?;
        if (now.st_uid, now.st_gid) == (st.st_uid, st.st_gid) {
            return Ok(());
        }
        let chown = |uid, gid| {
            rustix::fs::chownat(&place.dir, &place.name, uid, gid, AtFlags::SYMLINK_NOFOLLOW)
        };
        let gid = Some(Gid::from_raw(st.st_gid));
        let Err(e) = chown(Some(Uid::from_raw(st.st_uid)), gid) else {
            return Ok(());
        };
        if self.job.metadata.owner == OwnerMode::Always {
            // The contents are copied regardless, but the run counts as failed.
            self.failed(rel, format!("setting the owner: {e}"));
        } else {
            // Own groups can be set without special permissions.
            let _ = chown(None, gid);
            self.state().owner_skipped = true;
        }
        Ok(())
    }

    /// Copies the contents and returns their size.
    pub(crate) fn copy_data(
        &self,
        src: &File,
        dst: &File,
        st: &Stat,
        slow: bool,
    ) -> Result<u64, Fail> {
        let len = size(st);
        // Shares the data on btrfs and XFS; fails at once everywhere else.
        if len > 0 && rustix::fs::ioctl_ficlone(dst, src).is_ok() {
            self.control.bytes_done.fetch_add(len, Ordering::Relaxed);
            return Ok(size(&rustix::fs::fstat(dst).during("copying")?));
        }
        let mut copier = Copier {
            run: self,
            src,
            dst,
            in_kernel: true,
            block: slow.then(|| self.block_size()),
            unsynced: 0,
            // Many files are empty; do not prepare a large buffer for them.
            buffer: vec![0; usize::try_from(len).unwrap_or(BUFFER).clamp(4096, BUFFER)],
        };
        // Fewer blocks than the size requires: holes (or compression).
        if u64::try_from(st.st_blocks).unwrap_or(0) * 512 < len
            && let Some(end) = copier.sparse(len)?
        {
            copier.finish()?;
            return Ok(end);
        }
        let end = copier.range(0, u64::MAX)?;
        copier.finish()?;
        Ok(end)
    }

    fn delete(&self, item: &PlanItem, dirs: &mut Dirs<'_>) -> Result<bool, Fail> {
        let rel = &item.rel_path;
        if let Some(replacement) = &item.makes_way_for {
            if !self.is_way_clear(replacement) {
                return Ok(false);
            }
        } else {
            if self.plan.deletions_postponed() || self.copy_failures.load(Ordering::Relaxed) > 0 {
                (self.on_event)(Event::Postponed(item));
                self.state().postponed += 1;
                return Ok(false);
            }
            if !self.source_still_there() {
                return Ok(false);
            }
            // The scan may be a while ago. With `delete_excluded_in_target`, the entry may
            // well exist in the source.
            if !self.job.filter.delete_excluded_in_target {
                let there = rustix::fs::statat(&self.src_root, rel, AtFlags::SYMLINK_NOFOLLOW);
                match there {
                    Ok(_) => {
                        self.warn(
                            rel,
                            "not deleted, because it exists in the source now".into(),
                        );
                        return Ok(false);
                    }
                    Err(Errno::NOENT | Errno::NOTDIR) => {}
                    Err(e) => return Err(e).during("checking the source before deleting"),
                }
            }
        }
        let place = match dirs.place(rel) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).during("opening the parent directory"),
        };
        if !place.exists().during("reading the target")? {
            return Ok(false);
        }
        let versioned = self.job.delete.mode == DeleteMode::Versioned;
        if item.action == Action::DeleteDir {
            if versioned {
                self.versions.create_dir(&self.root, rel)?;
            }
            place.rmdir().during("deleting the directory")?;
        } else if versioned {
            self.versions.take(self, &place, rel)?;
        } else {
            place.unlink().during("deleting")?;
        }
        Ok(true)
    }

    /// Entries only make way if their replacement can be read. That it cannot is reported
    /// when it is to be copied.
    fn is_way_clear(&self, replacement: &Path) -> bool {
        let mut known = self
            .way_clear
            .lock()
            .expect("no panic while holding the lock");
        *known.entry(replacement.to_owned()).or_insert_with(|| {
            self.src_stat(replacement).is_ok_and(|st| {
                match rustix::fs::FileType::from_raw_mode(st.st_mode) {
                    rustix::fs::FileType::RegularFile => self.open_source(replacement).is_ok(),
                    _ => true,
                }
            })
        })
    }

    /// Checked once before the first deletion: a source that has become empty since the
    /// scan must not empty the target.
    fn source_still_there(&self) -> bool {
        if self.source_checked.load(Ordering::Relaxed) {
            return true;
        }
        let found = rustix::fs::Dir::read_from(&self.src_root).and_then(|mut d| {
            while let Some(e) = d.read() {
                if !matches!(e?.file_name().to_bytes(), b"." | b"..") {
                    return Ok(true);
                }
            }
            Ok(false)
        });
        match found {
            Ok(true) => {
                self.source_checked.store(true, Ordering::Relaxed);
                return true;
            }
            Ok(false) => self.abort(AbortReason::SourceLost("it is empty now".into())),
            Err(e) => self.abort(AbortReason::SourceLost(e.to_string())),
        }
        false
    }

    fn rename_case(&self, from: &Path, to: &Path, dirs: &mut Dirs<'_>) -> Result<(), Fail> {
        let what = "renaming";
        let from = dirs.place(from).during("opening the parent directory")?;
        let to = from.sibling(to.file_name().unwrap_or_default());
        let id = |s: Stat| (s.st_dev, s.st_ino);
        let same = match to.stat() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return from.rename_to(&to).during(what);
            }
            Err(e) => return Err(e).during("reading the target"),
            Ok(st) => id(st) == id(from.stat().during("reading the target")?),
        };
        if !same {
            return Err(Fail::Other(
                "the new name appeared in the target after planning".into(),
            ));
        }
        // Both names refer to the same entry. Not every filesystem changes the case of a
        // name directly.
        let renamed = from.rename_to(&to).is_ok() && {
            let mut list = rustix::fs::Dir::read_from(&*to.dir).during(what)?;
            let wanted = std::os::unix::ffi::OsStrExt::as_bytes(to.name.as_os_str());
            std::iter::from_fn(|| list.read())
                .any(|e| e.is_ok_and(|e| e.file_name().to_bytes() == wanted))
        };
        if !renamed {
            // Not the name of a temporary file: those are deleted if they are left over.
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let between = from.sibling(format!(".artsync-rename-{id:016x}"));
            from.rename_to(&between).during(what)?;
            if let Err(e) = between.rename_to(&to) {
                let _ = between.rename_to(&from);
                return Err(e).during(what);
            }
        }
        Ok(())
    }

    /// Final permissions and times of directories, children first.
    fn finish_dirs(&self, items: &[PlanItem]) {
        // Without write access for the parent, which may already have its final permissions.
        let mut dirs = Dirs::new(&self.root, self.job.behaviour.one_filesystem, None);
        let mut created = std::mem::take(
            &mut *self
                .created
                .lock()
                .expect("no panic while holding the lock"),
        );
        let planned: BTreeSet<&Path> = items
            .iter()
            .filter(|i| i.action != Action::Skip(SkipReason::LeftOut))
            .map(|i| i.rel_path.as_path())
            .collect();
        // After an abort (or without `metadata.times`) directories need their permissions
        // nevertheless; their times are left for the next run.
        for rel in created.iter().rev() {
            if self.stopped() || !planned.contains(rel.as_path()) {
                let r = self.src_stat(rel).and_then(|st| {
                    let p = dirs.place(rel).during("opening the parent directory")?;
                    self.set_metadata(&p, rel, &st)
                });
                if let Err(e) = r {
                    self.warn(rel, e.to_string());
                }
            }
        }
        for item in items {
            // Skipped entries and conflicts follow in the plan. Not even their time may be
            // changed: they would look up to date in the next run.
            if !matches!(item.action, Action::UpdateMeta | Action::SetDirTimes) {
                continue;
            }
            if !self.go_on() {
                return;
            }
            let rel = &item.rel_path;
            let is_new = created.remove(rel);
            let r: Result<(), Fail> = (|| {
                let st = self.src_stat(rel)?;
                let place = dirs.place(rel).during("opening the parent directory")?;
                if is_new || item.action == Action::UpdateMeta {
                    self.set_metadata(&place, rel, &st)?;
                    if self.job.metadata.mode {
                        self.unlocked().remove(rel);
                    }
                }
                if let Some(mode) = self.unlocked().remove(rel) {
                    rustix::fs::chmodat(&place.dir, &place.name, mode, AtFlags::empty())
                        .during("restoring the permissions")?;
                }
                if self.job.metadata.times {
                    set_mtime(&place, &st).during("setting the time")?;
                }
                Ok(())
            })();
            match r {
                Ok(()) => self.succeeded(item),
                // The directory could not be created, which has been reported.
                Err(e) if e.errno() == Some(Errno::NOENT) => {}
                Err(e) => self.warn(rel, e.to_string()),
            }
        }
    }

    fn unlocked(&self) -> MutexGuard<'_, BTreeMap<PathBuf, Mode>> {
        self.unlocked
            .lock()
            .expect("no panic while holding the lock")
    }

    /// Restores permissions of directories that were made writable and are not part of the
    /// plan, or were not reached.
    fn relock(&self) {
        let mut dirs = Dirs::new(&self.root, self.job.behaviour.one_filesystem, None);
        let left = std::mem::take(&mut *self.unlocked());
        for (rel, mode) in left.iter().rev() {
            let r = dirs.place(rel).and_then(|p| {
                Ok(rustix::fs::chmodat(
                    &p.dir,
                    &p.name,
                    *mode,
                    AtFlags::empty(),
                )?)
            });
            match r {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    self.warn(rel, format!("restoring the permissions: {e}"));
                }
                _ => {}
            }
        }
    }

    /// Waits until everything is on the device; only then may it be unplugged.
    fn sync(&self) {
        if self.job.behaviour.fsync == FsyncMode::Off {
            return;
        }
        self.control.syncing.store(true, Ordering::Relaxed);
        let r = rustix::fs::syncfs(&self.root)
            .map_err(io::Error::from)
            .and_then(|()| self.versions.sync());
        self.control.syncing.store(false, Ordering::Relaxed);
        self.written(r);
    }
}

struct Copier<'a> {
    run: &'a Run<'a>,
    src: &'a File,
    dst: &'a File,
    in_kernel: bool,
    /// For slow targets: wait for the device after this many bytes.
    block: Option<u64>,
    /// Written since then.
    unsynced: u64,
    buffer: Vec<u8>,
}

impl Copier<'_> {
    fn finish(&mut self) -> Result<(), Fail> {
        match self.block {
            Some(_) if self.unsynced > 0 => self.run.flush_rest(self.unsynced),
            _ => Ok(()),
        }
    }

    /// Copies only the parts that contain data. `None` if holes cannot be found.
    fn sparse(&mut self, len: u64) -> Result<Option<u64>, Fail> {
        use rustix::fs::SeekFrom::{Data, Hole};
        let mut pos = 0;
        while pos < len {
            let start = match rustix::fs::seek(self.src, Data(pos)) {
                Ok(p) => p,
                Err(Errno::NXIO) => break,
                Err(_) if pos == 0 => return Ok(None),
                Err(e) => return Err(e).during("reading the source"),
            };
            let end = rustix::fs::seek(self.src, Hole(start)).during("reading the source")?;
            self.count(start.min(len) - pos);
            let copied = self.range(start, end)?;
            pos = end;
            if copied < end {
                // Truncated meanwhile; the caller notices that the size differs.
                return Ok(Some(copied));
            }
        }
        // The rest is a hole. At the same time, this sets the size.
        self.count(len.saturating_sub(pos));
        rustix::fs::ftruncate(self.dst, len.max(pos)).during("writing")?;
        Ok(Some(len.max(pos)))
    }

    fn count(&self, bytes: u64) {
        self.run
            .control
            .bytes_done
            .fetch_add(bytes, Ordering::Relaxed);
    }

    /// Copies from `pos` to `end` or the end of the file and returns where it stopped.
    fn range(&mut self, mut pos: u64, end: u64) -> Result<u64, Fail> {
        let start = pos;
        while pos < end {
            if !self.run.go_on() {
                return Err(Fail::Cancelled);
            }
            let want = usize::try_from(end - pos).unwrap_or(usize::MAX).min(CHUNK);
            let want = match self.block {
                Some(b) => want.min(usize::try_from(b - self.unsynced).unwrap_or(want)),
                None => want,
            };
            let n = if self.in_kernel {
                let (mut from, mut to) = (pos, pos);
                match rustix::fs::copy_file_range(
                    self.src,
                    Some(&mut from),
                    self.dst,
                    Some(&mut to),
                    want,
                ) {
                    // Some filesystems wrongly report the end of the file.
                    Ok(0) if pos == start => {
                        self.in_kernel = false;
                        continue;
                    }
                    Ok(n) => n,
                    Err(Errno::INTR) => continue,
                    Err(
                        Errno::XDEV
                        | Errno::NOSYS
                        | Errno::INVAL
                        | Errno::OPNOTSUPP
                        | Errno::PERM
                        | Errno::BADF,
                    ) => {
                        self.in_kernel = false;
                        continue;
                    }
                    Err(e) => return Err(e).during("copying"),
                }
            } else {
                let part_len = want.min(self.buffer.len());
                let part = &mut self.buffer[..part_len];
                match self.src.read_at(part, pos) {
                    Ok(n) => {
                        self.dst.write_all_at(&part[..n], pos).during("writing")?;
                        n
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e).during("reading the source"),
                }
            };
            if n == 0 {
                break;
            }
            pos += n as u64;
            self.count(n as u64);
            if let Some(block) = self.block {
                self.unsynced += n as u64;
                if self.unsynced >= block {
                    self.run.flush_block(self.dst, self.unsynced)?;
                    self.unsynced = 0;
                }
            } else {
                self.run.limit_unwritten(n as u64);
            }
        }
        Ok(pos)
    }
}

fn is_full(e: &Fail) -> bool {
    matches!(e.errno(), Some(Errno::NOSPC | Errno::DQUOT))
}

/// A temporary entry that is removed unless it was renamed.
struct Temp(Option<Place>);

impl Temp {
    fn place(&self) -> &Place {
        self.0.as_ref().expect("only taken by `rename_to`")
    }

    fn create(&self, mode: Mode) -> io::Result<File> {
        let p = self.place();
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        Ok(File::from(rustix::fs::openat(
            &p.dir, &p.name, flags, mode,
        )?))
    }

    fn rename_to(mut self, place: &Place) -> io::Result<()> {
        self.place().rename_to(place)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = p.unlink();
        }
    }
}

pub(crate) fn size(st: &Stat) -> u64 {
    u64::try_from(st.st_size).unwrap_or(0)
}

pub(crate) fn set_mtime(place: &Place, st: &Stat) -> io::Result<()> {
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        last_modification: Timespec {
            tv_sec: st.st_mtime,
            tv_nsec: st.st_mtime_nsec as _,
        },
    };
    Ok(rustix::fs::utimensat(
        &place.dir,
        &place.name,
        &times,
        AtFlags::SYMLINK_NOFOLLOW,
    )?)
}

/// What the versions need to copy files to another filesystem.
pub(crate) trait CopyData {
    fn root(&self) -> &OwnedFd;
    fn copy(&self, src: &File, dst: &File, st: &Stat) -> Result<u64, Fail>;
}

impl CopyData for Run<'_> {
    fn root(&self) -> &OwnedFd {
        &self.root
    }

    fn copy(&self, src: &File, dst: &File, st: &Stat) -> Result<u64, Fail> {
        let before = self.control.bytes_done.load(Ordering::Relaxed);
        // The versions may be on another device.
        let r = self.copy_data(src, dst, st, false);
        self.control.bytes_done.store(before, Ordering::Relaxed);
        r
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;

    use super::*;
    use crate::plan::{PlanOptions, plan_job};
    use crate::scan::ScanControl;

    thread_local! {
        /// How many copies the device damages.
        static DAMAGE: Cell<u32> = const { Cell::new(0) };
    }

    pub(super) fn damage(copy: &OwnedFd) {
        let left = DAMAGE.get();
        if left > 0 {
            DAMAGE.set(left - 1);
            use std::os::fd::AsRawFd;
            let path = format!("/proc/self/fd/{}", copy.as_raw_fd());
            let f = File::options().write(true).open(path).unwrap();
            f.write_all_at(b"X", 2).unwrap();
        }
    }

    #[test]
    fn a_damaged_copy_does_not_replace_anything() {
        let dir = tempfile::tempdir().unwrap();
        let (s, t) = (dir.path().join("s"), dir.path().join("t"));
        for (d, text) in [(&s, "new contents"), (&t, "old")] {
            fs::create_dir(d).unwrap();
            fs::write(d.join("f"), text).unwrap();
        }
        fs::write(t.join("surplus"), "").unwrap();
        let mut job = Job::new("x", &s, &t);
        job.behaviour.parallel_copies = 1;
        job.behaviour.verify = true;
        job.behaviour.retry_delay_s = 0;
        job.safety.max_delete_percent = 100;
        let run = |job: &Job, damaged| {
            let plan =
                plan_job("x", job, &PlanOptions::default(), &ScanControl::default()).unwrap();
            DAMAGE.set(damaged);
            let allow = Allow::default();
            execute(&plan, job, &allow, &RunControl::default(), &|_| {}).unwrap()
        };
        let r = run(&job, 1);
        assert_eq!((r.failures.len(), r.verified), (1, 0));
        assert!(r.failures[0].message.contains("not the same"), "{r:?}");
        assert_eq!(fs::read_to_string(t.join("f")).unwrap(), "old");
        // Neither the copy nor the deletion.
        assert_eq!(fs::read_dir(&t).unwrap().count(), 2);

        job.behaviour.retry = 1;
        let r = run(&job, 1);
        assert_eq!((r.status(), r.verified), (RunStatus::Success, 1));
        assert_eq!(fs::read_to_string(t.join("f")).unwrap(), "new contents");
        assert!(!t.join("surplus").exists());
    }
}
