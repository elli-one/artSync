//! Fast mode (`behaviour.fast_mode`): what the target contained at the end of the last run
//! is kept in a file, so that the next run does not have to scan it.
//!
//! The saved state is only a shortcut, never the truth. It is used if nothing speaks
//! against it, and everything a plan is going to change is compared with the real target
//! first ([`verify`]). It is removed before a run changes anything and written again after
//! a good end, so an interrupted run never leaves an outdated one.
//!
//! What it cannot notice at once is a change by someone else to an entry that is not part
//! of the plan. A complete scan finds it (`behaviour.full_scan_every`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use artsync_config::{CompareMethod, FsyncMode, Job, normalize};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::entry::{Entry, Kind, Timestamp};
use crate::exec::{Report, RunStatus};
use crate::mounts::resolve;
use crate::names::show;
use crate::plan::{Action, Plan, version_dir_in_target};
use crate::scan::{ExcludeReason, Excluded, ScanResult, stat_entry};
use crate::target::TargetInfo;
use crate::target_fs::open_root;

const FORMAT: u32 = 1;
const EXTENSION: &str = "state";
/// Entries compared with the real target before the saved state is used.
const SAMPLES: usize = 100;

/// Where the contents of the target are known from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetScan {
    /// Fast mode is off.
    Full,
    /// Fast mode is on, but the target was scanned nevertheless.
    FullBecause(String),
    Saved {
        /// The last complete scan.
        scanned: jiff::Timestamp,
        /// Runs without a complete scan since then, including this one.
        runs: u32,
        every: u32,
    },
}

impl std::fmt::Display for TargetScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full => f.write_str("complete scan of the target"),
            Self::FullBecause(why) => write!(f, "complete scan of the target: {why}"),
            Self::Saved {
                scanned,
                runs,
                every,
            } => write!(
                f,
                "target not scanned; last complete scan {}, {} until the next one",
                scanned
                    .to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%Y-%m-%d %H:%M"),
                match every.saturating_sub(runs + 1) {
                    0 => "no more runs".to_owned(),
                    1 => "1 run".to_owned(),
                    n => format!("{n} runs"),
                }
            ),
        }
    }
}

/// First line of the file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Header {
    format: u32,
    /// Resolved path.
    target: PathBuf,
    device: String,
    scanned: jiff::Timestamp,
    runs: u32,
    /// See [`scope`].
    job: Job,
    entries: u64,
    excluded: u64,
}

/// The contents of a target.
#[derive(Debug)]
pub(crate) struct Snapshot {
    pub scan: ScanResult,
    scanned: jiff::Timestamp,
    /// Runs without a complete scan since then.
    runs: u32,
}

/// The state for a job, if there is one that belongs to the target.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub snapshot: Option<Snapshot>,
    /// Why the target has to be scanned nevertheless.
    pub full: Option<String>,
}

impl Loaded {
    fn full(why: impl Into<String>) -> Self {
        Self {
            snapshot: None,
            full: Some(why.into()),
        }
    }
}

/// Name of the file for a job. Jobs with the same ID may exist in several directories.
pub fn file_name(job_id: &str, job_file: &Path) -> String {
    let id: String = job_id
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .take(60)
        .collect();
    let hash = checksum(job_file.as_os_str().as_bytes());
    format!("{id}_{hash:016x}.{EXTENSION}")
}

/// The part of the job that determines what the state contains. After any other change,
/// the target is scanned: that costs time once, a wrong guess could cost more.
fn scope(job: &Job) -> Job {
    let mut j = Job::new("", &job.source, &job.target);
    j.compare = job.compare.clone();
    j.filter = job.filter.clone();
    j.delete = job.delete.clone();
    j.metadata = job.metadata.clone();
    j.behaviour = job.behaviour.clone();
    j.behaviour.full_scan_every = 0;
    j
}

/// Settings that fast mode cannot be combined with.
fn unsuitable(job: &Job) -> Option<&'static str> {
    if job.compare.method == CompareMethod::Hash {
        Some("the contents of files can only be compared by reading the target")
    } else if job.metadata.xattr || job.metadata.acl {
        Some("extended attributes and ACLs can only be compared by reading the target")
    } else if job.behaviour.fsync == FsyncMode::Off {
        Some("without fsync, it is not certain that the last run is really on the device")
    } else {
        None
    }
}

/// Reads the state and decides whether it can be used. `target` is a resolved path.
pub(crate) fn load(
    file: &Path,
    job: &Job,
    target: &Path,
    device: Option<&str>,
    full_scan: bool,
) -> Loaded {
    if let Some(why) = unsuitable(job) {
        return Loaded::full(why);
    }
    let (header, scan) = match read(file, target) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Loaded::full("there is no saved state from a successful run");
        }
        Err(e) => return Loaded::full(format!("the saved state cannot be used ({e})")),
    };
    if header.target != target || header.job != scope(job) {
        return Loaded::full("the job was changed since the last run");
    }
    if device != Some(header.device.as_str()) {
        return Loaded::full("the target is on another device than in the last run");
    }
    let every = job.behaviour.full_scan_every;
    let full = if full_scan {
        Some("requested (--full-scan)".into())
    } else if header.runs + 1 >= every {
        Some(format!("due every {every} runs"))
    } else {
        None
    };
    Loaded {
        snapshot: Some(Snapshot {
            scan,
            scanned: header.scanned,
            runs: header.runs,
        }),
        full,
    }
}

/// Differences that matter between what is saved and what is there.
struct Same {
    tolerance_ms: u64,
    links: bool,
    inodes: bool,
}

impl Same {
    fn new(job: &Job, info: &TargetInfo) -> Self {
        Self {
            // FAT and some servers round the time when it leaves the cache.
            tolerance_ms: if info.unix_permissions { 0 } else { 2000 },
            links: info.hard_links,
            // Some network and FUSE filesystems number their files anew every time.
            inodes: info.hard_links && job.behaviour.hardlinks,
        }
    }

    fn check(&self, a: &Entry, b: &Entry) -> bool {
        let is_file = a.kind == Kind::File;
        a.kind == b.kind
            && a.size == b.size
            && (a.mtime == b.mtime || a.mtime.abs_diff_ms(b.mtime) < self.tolerance_ms)
            && (a.mode, a.uid, a.gid) == (b.mode, b.uid, b.gid)
            && (!is_file || !self.links || a.nlink == b.nlink)
            && (!is_file || !self.inodes || a.ino == b.ino)
    }
}

impl Snapshot {
    /// A target that was just scanned.
    pub fn of_scan(scan: ScanResult) -> Self {
        Self {
            scan,
            scanned: jiff::Timestamp::now(),
            runs: 0,
        }
    }

    pub fn origin(&self, job: &Job) -> TargetScan {
        TargetScan::Saved {
            scanned: self.scanned,
            runs: self.runs + 1,
            every: job.behaviour.full_scan_every,
        }
    }

    fn find(&self, rel: &Path) -> Option<&Entry> {
        let e = &self.scan.entries;
        let i = e.binary_search_by(|e| e.rel_path.as_path().cmp(rel)).ok()?;
        Some(&e[i])
    }

    /// Looks at the root directory and at some entries: is it still the same target?
    pub fn probe(&self, job: &Job, info: &TargetInfo) -> Result<(), String> {
        let unreadable = |e: io::Error| format!("it cannot be compared with the saved state: {e}");
        let version_dir = version_dir_in_target(job);
        let first = |p: &Path| p.iter().next().map(ToOwned::to_owned);
        let ignored = version_dir.as_deref().and_then(first);
        let mut there = BTreeSet::new();
        for e in fs::read_dir(&job.target).map_err(unreadable)? {
            there.insert(e.map_err(unreadable)?.file_name());
        }
        let excluded = self.scan.excluded.iter().map(|e| &e.rel_path);
        let known: BTreeSet<_> = self
            .scan
            .entries
            .iter()
            .map(|e| &e.rel_path)
            .chain(excluded)
            .filter_map(|p| first(p))
            .collect();
        let mut different = there.symmetric_difference(&known);
        if let Some(name) = different.find(|n| Some(*n) != ignored.as_ref()) {
            return Err(changed(Path::new(name)));
        }
        let root = open_root(&job.target).map_err(unreadable)?;
        let entries = &self.scan.entries;
        let step = entries.len().div_ceil(SAMPLES).max(1);
        // Others every time.
        let start = (self.runs as usize * 7) % step;
        let same = Same::new(job, info);
        for e in entries.iter().skip(start).step_by(step) {
            compare_one(&root, &e.rel_path, Some(e), &same)?;
        }
        Ok(())
    }

    /// Everything that differs from the saved state although no run changed it.
    pub fn deviations(&self, now: &ScanResult, job: &Job, info: &TargetInfo) -> Vec<PathBuf> {
        let same = Same::new(job, info);
        let mut out = Vec::new();
        let (mut a, mut b) = (
            self.scan.entries.iter().peekable(),
            now.entries.iter().peekable(),
        );
        loop {
            let order = match (a.peek(), b.peek()) {
                (None, None) => return out,
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(x), Some(y)) => x.rel_path.cmp(&y.rel_path),
            };
            let x = order.is_le().then(|| a.next()).flatten();
            let y = order.is_ge().then(|| b.next()).flatten();
            let equal = matches!((x, y), (Some(x), Some(y)) if same.check(x, y));
            if !equal && let Some(e) = x.or(y) {
                out.push(e.rel_path.clone());
            }
        }
    }
}

fn changed(rel: &Path) -> String {
    format!("it was changed since the last run: {}", show(rel))
}

fn compare_one(
    root: &OwnedFd,
    rel: &Path,
    expected: Option<&Entry>,
    same: &Same,
) -> Result<(), String> {
    let found = stat_entry(root, rel).map_err(|e| format!("{}: {e}", show(rel)))?;
    match (expected, found) {
        (None, None) => Ok(()),
        (Some(a), Some(b)) if same.check(a, &b) => Ok(()),
        _ => Err(changed(rel)),
    }
}

/// Is everything that the plan changes as saved? Only then is the plan the same as after a
/// complete scan, as far as its actions are concerned.
pub(crate) fn verify(
    plan: &Plan,
    snapshot: &Snapshot,
    job: &Job,
    info: &TargetInfo,
    threads: Option<usize>,
) -> Result<(), String> {
    let mut paths = BTreeSet::new();
    for i in &plan.items {
        match i.action {
            // Would have to be taken into account for all other paths.
            Action::RenameCase => return Err("names have to be changed".into()),
            Action::Skip(_) | Action::Conflict(_) => {}
            _ => {
                paths.insert(i.rel_path.as_path());
                paths.extend(i.link_to.as_deref());
            }
        }
    }
    let root = open_root(&job.target).map_err(|e| e.to_string())?;
    let same = Same::new(job, info);
    let check = |rel: &&Path| {
        let expected = snapshot.find(rel);
        // Nothing can exist in a directory that does not.
        let parent = rel.parent().filter(|p| !p.as_os_str().is_empty());
        if expected.is_none() && parent.is_some_and(|p| snapshot.find(p).is_none()) {
            return Ok(());
        }
        compare_one(&root, rel, expected, &same)
    };
    let paths: Vec<_> = paths.into_iter().collect();
    let run = || paths.par_iter().map(check).collect::<Result<(), _>>();
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads.unwrap_or(0))
        .build()
        .map_err(|e| e.to_string())?
        .install(run)
}

/// Removes the state of every job whose target contains `target` or is contained in it.
/// Has to be done before anything is changed there.
pub fn discard(dir: &Path, target: &Path) -> io::Result<()> {
    let target = resolve(target)?;
    let files = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let mut removed = false;
    for f in files {
        let path = f?.path();
        if path.extension().is_none_or(|e| e != EXTENSION) {
            continue;
        }
        let affected = match File::open(&path).and_then(|f| header(&mut BufReader::new(f))) {
            Ok((h, _)) => h.target.starts_with(&target) || target.starts_with(&h.target),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            // Useless anyway.
            Err(_) => true,
        };
        if affected {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => removed = true,
            }
        }
    }
    if removed {
        // It must not come back after a power failure.
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Saves what the target contains after a run. Everything the run touched is read from
/// the target again. Returns why nothing was saved.
pub fn save(file: &Path, plan: &Plan, job: &Job, report: &Report) -> Result<(), String> {
    if let Some(why) = unsuitable(job) {
        return Err(why.into());
    }
    if !matches!(report.status(), RunStatus::Success | RunStatus::Warnings) {
        return Err("the run was not successful".into());
    }
    let (Some(old), Some(device)) = (&plan.contents, &plan.target_device) else {
        return Err("the device of the target is not known".into());
    };
    if !old.scan.errors.is_empty() {
        return Err("not everything in the target can be read".into());
    }
    if !old.scan.other_fs.is_empty() {
        return Err("other filesystems are mounted in the target".into());
    }
    let root = open_root(&job.target).map_err(|e| e.to_string())?;
    let id = rustix::fs::fstat(&root)
        .map(|s| (s.st_dev, s.st_ino))
        .map_err(|e| e.to_string())?;
    let expected = plan.roots.is_some_and(|r| match r.target {
        Some(t) => t == id,
        None => r.target_dev == id.0,
    });
    if !expected {
        return Err("the target is no longer the directory of the run".into());
    }

    let touched = touched(plan, old)?;
    let mut entries: BTreeMap<&Path, Entry> = BTreeMap::new();
    for rel in &touched {
        let e = stat_entry(&root, rel).map_err(|e| format!("{}: {e}", show(rel)))?;
        if let Some(e) = e {
            entries.insert(rel, e);
        }
    }
    let unchanged = old.scan.entries.iter();
    let unchanged = unchanged.filter(|e| !touched.contains(&e.rel_path));
    let mut all: Vec<&Entry> = unchanged.chain(entries.values()).collect();
    all.sort_unstable_by(|a, b| a.rel_path.cmp(&b.rel_path));
    if all.iter().any(|e| e.dev != id.0) {
        return Err("the target extends over several filesystems".into());
    }
    let mut excluded = old.scan.excluded.clone();
    if let Some(v) = version_dir_in_target(job)
        && !excluded.iter().any(|e| e.rel_path == v)
        && stat_entry(&root, &v).map_err(|e| e.to_string())?.is_some()
    {
        // Created by this run.
        excluded.push(Excluded {
            rel_path: v,
            reason: ExcludeReason::Reserved,
        });
    }

    let fast = matches!(plan.target_scan, TargetScan::Saved { .. });
    let header = Header {
        format: FORMAT,
        target: resolve(&job.target).map_err(|e| e.to_string())?,
        device: device.clone(),
        scanned: old.scanned,
        runs: if fast { old.runs + 1 } else { 0 },
        job: scope(job),
        entries: all.len() as u64,
        excluded: excluded.len() as u64,
    };
    write(file, &header, &all, &excluded).map_err(|e| format!("{}: {e}", file.display()))
}

/// All paths whose entry in the target may be different after the run.
fn touched(plan: &Plan, old: &Snapshot) -> Result<BTreeSet<PathBuf>, String> {
    let mut out = BTreeSet::new();
    for i in &plan.items {
        match i.action {
            Action::RenameCase => return Err("names were changed".into()),
            Action::Skip(_) | Action::Conflict(_) => continue,
            _ => {}
        }
        for p in [Some(&i.rel_path), i.link_to.as_ref()]
            .into_iter()
            .flatten()
        {
            // The time of the directory changes, too.
            let parents = p.ancestors().take(2).filter(|p| !p.as_os_str().is_empty());
            out.extend(parents.map(Path::to_owned));
        }
    }
    // The number of links changes for all names of a file.
    let mut names: HashMap<u64, Vec<&Path>> = HashMap::new();
    for e in &old.scan.entries {
        if e.kind == Kind::File && e.nlink > 1 {
            names.entry(e.ino).or_default().push(&e.rel_path);
        }
    }
    for group in names.values() {
        if group.iter().any(|p| out.contains(*p)) {
            out.extend(group.iter().map(|p| (*p).to_owned()));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ file format
//
// A line of JSON, the entries (each path relative to the previous one, numbers as LEB128),
// the excluded entries, a checksum.

/// FNV-1a.
fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn put(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn put_path<'p>(out: &mut Vec<u8>, before: &mut &'p [u8], path: &'p Path) {
    let path = path.as_os_str().as_bytes();
    let shared = before.iter().zip(path).take_while(|(a, b)| a == b).count();
    put(out, shared as u64);
    put_bytes(out, &path[shared..]);
    *before = path;
}

const REASONS: [ExcludeReason; 5] = [
    ExcludeReason::Pattern,
    ExcludeReason::Size,
    ExcludeReason::NotIncluded,
    ExcludeReason::Symlink,
    ExcludeReason::Reserved,
];

fn write(
    file: &Path,
    header: &Header,
    entries: &[&Entry],
    excluded: &[Excluded],
) -> io::Result<()> {
    let mut out = serde_json::to_vec(header)?;
    out.push(b'\n');
    let mut before: &[u8] = b"";
    for e in entries {
        put_path(&mut out, &mut before, &e.rel_path);
        out.push(match e.kind {
            Kind::File => 0,
            Kind::Dir => 1,
            Kind::Symlink { .. } => 2,
            Kind::Other => 3,
        });
        if let Kind::Symlink { target } = &e.kind {
            put_bytes(&mut out, target.as_os_str().as_bytes());
        }
        // The sign goes to the lowest bit.
        let secs = e.mtime.secs;
        put(&mut out, ((secs << 1) ^ (secs >> 63)) as u64);
        for n in [e.mtime.nanos, e.mode, e.uid, e.gid] {
            put(&mut out, n.into());
        }
        for n in [e.size, e.ino, e.nlink] {
            put(&mut out, n);
        }
    }
    let mut before: &[u8] = b"";
    for e in excluded {
        put_path(&mut out, &mut before, &e.rel_path);
        let reason = REASONS.iter().position(|r| *r == e.reason);
        out.push(reason.unwrap_or(0) as u8);
    }
    let sum = checksum(&out);
    out.extend_from_slice(&sum.to_le_bytes());

    let dir = file.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir)?;
    let temp = file.with_extension("tmp");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    f.write_all(&out)?;
    f.sync_all()?;
    fs::rename(&temp, file)
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// Returns the header and its length.
fn header(r: &mut impl BufRead) -> io::Result<(Header, usize)> {
    let mut line = Vec::new();
    r.read_until(b'\n', &mut line)?;
    let v: serde_json::Value = serde_json::from_slice(&line)?;
    if v["format"] != FORMAT {
        return Err(invalid("written by another version"));
    }
    Ok((serde_json::from_value(v)?, line.len()))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    fn byte(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn number(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            n |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
        None
    }

    fn small(&mut self) -> Option<u32> {
        self.number()?.try_into().ok()
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.number()?).ok()?;
        self.bytes(n)
    }

    fn path(&mut self, before: &mut Vec<u8>) -> Option<PathBuf> {
        let shared = usize::try_from(self.number()?).ok()?;
        if shared > before.len() {
            return None;
        }
        before.truncate(shared);
        before.extend_from_slice(self.string()?);
        Some(to_path(before))
    }

    fn entry(&mut self, before: &mut Vec<u8>) -> Option<Entry> {
        let rel_path = self.path(before)?;
        let kind = match self.byte()? {
            0 => Kind::File,
            1 => Kind::Dir,
            2 => Kind::Symlink {
                target: to_path(self.string()?),
            },
            3 => Kind::Other,
            _ => return None,
        };
        let secs = self.number()?;
        Some(Entry {
            rel_path,
            kind,
            mtime: Timestamp {
                secs: (secs >> 1) as i64 ^ -((secs & 1) as i64),
                nanos: self.small()?,
            },
            mode: self.small()?,
            uid: self.small()?,
            gid: self.small()?,
            size: self.number()?,
            ino: self.number()?,
            nlink: self.number()?,
            dev: 0,
        })
    }
}

fn to_path(bytes: &[u8]) -> PathBuf {
    std::ffi::OsString::from_vec(bytes.to_vec()).into()
}

fn read(file: &Path, target: &Path) -> io::Result<(Header, ScanResult)> {
    let data = fs::read(file)?;
    let damaged = || invalid("the file is damaged");
    let (body, sum) = data.split_last_chunk::<8>().ok_or_else(damaged)?;
    let (header, start) = header(&mut &body[..])?;
    if checksum(body) != u64::from_le_bytes(*sum) {
        return Err(damaged());
    }
    // The number of a device may be another one every time it is connected.
    let dev = match fs::metadata(target) {
        Ok(m) => std::os::unix::fs::MetadataExt::dev(&m),
        Err(_) => return Err(invalid("the target is missing")),
    };
    let mut r = Reader(&body[start..]);
    let mut scan = ScanResult::empty(target);
    let mut before = Vec::new();
    for _ in 0..header.entries {
        let e = r.entry(&mut before).ok_or_else(damaged)?;
        scan.entries.push(Entry { dev, ..e });
    }
    before.clear();
    for _ in 0..header.excluded {
        let rel_path = r.path(&mut before).ok_or_else(damaged)?;
        let reason = r.byte().and_then(|b| REASONS.get(usize::from(b)).copied());
        scan.excluded.push(Excluded {
            rel_path,
            reason: reason.ok_or_else(damaged)?,
        });
    }
    let sorted = scan.entries.is_sorted_by(|a, b| a.rel_path < b.rel_path);
    let inside = |p: &Path| normalize(p) == p && p.is_relative();
    if !r.0.is_empty() || !sorted || !scan.entries.iter().all(|e| inside(&e.rel_path)) {
        return Err(damaged());
    }
    Ok((header, scan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn entry(path: &[u8], kind: Kind, secs: i64) -> Entry {
        Entry {
            rel_path: to_path(path),
            kind,
            size: u64::MAX,
            mtime: Timestamp {
                secs,
                nanos: 999_999_999,
            },
            mode: 0o7777,
            uid: u32::MAX,
            gid: 0,
            dev: 0,
            ino: 1 << 40,
            nlink: 3,
        }
    }

    #[test]
    fn writing_and_reading() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("x/a.state");
        let link = Kind::Symlink {
            target: OsStr::from_bytes(b"../\xff").into(),
        };
        let mut entries = vec![
            entry(b"a", Kind::Dir, i64::MIN),
            entry(b"a/caf\xe9\n", Kind::File, -1),
            entry(b"a/cafe", link, 0),
            entry("ü".as_bytes(), Kind::Other, i64::MAX),
        ];
        entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        let excluded = vec![
            Excluded {
                rel_path: "z/y".into(),
                reason: ExcludeReason::Reserved,
            },
            Excluded {
                rel_path: "z".into(),
                reason: ExcludeReason::Pattern,
            },
        ];
        let header = Header {
            format: FORMAT,
            target: d.path().into(),
            device: "uuid:1".into(),
            scanned: jiff::Timestamp::now(),
            runs: 3,
            job: scope(&Job::new("J", "/s", "/t")),
            entries: 4,
            excluded: 2,
        };
        let refs: Vec<_> = entries.iter().collect();
        write(&file, &header, &refs, &excluded).unwrap();
        let (h, mut s) = read(&file, d.path()).unwrap();
        for e in &mut s.entries {
            assert_ne!(e.dev, 0);
            e.dev = 0;
        }
        assert_eq!((h.runs, s.entries, s.excluded), (3, entries, excluded));

        // Whatever is damaged is noticed, and nothing panics.
        let good = fs::read(&file).unwrap();
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x10;
            fs::write(&file, &bad).unwrap();
            assert!(read(&file, d.path()).is_err(), "byte {i}");
            fs::write(&file, &good[..i]).unwrap();
            assert!(read(&file, d.path()).is_err(), "length {i}");
        }
    }

    #[test]
    fn discarding() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("state");
        let save = |name: &str, target: &str| {
            let header = Header {
                format: FORMAT,
                target: target.into(),
                device: "uuid:1".into(),
                scanned: jiff::Timestamp::now(),
                runs: 0,
                job: scope(&Job::new("J", "/s", target)),
                entries: 0,
                excluded: 0,
            };
            write(&dir.join(name), &header, &[], &[]).unwrap();
        };
        discard(&dir, Path::new("/x")).unwrap();
        for (name, target) in [
            ("same.state", "/x/t"),
            ("inside.state", "/x/t/sub"),
            ("above.state", "/x"),
            ("other.state", "/x/t2"),
        ] {
            save(name, target);
        }
        fs::write(dir.join("broken.state"), "{}").unwrap();
        discard(&dir, Path::new("/x/t")).unwrap();
        let left: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1);
        assert!(dir.join("other.state").exists());
    }
}
