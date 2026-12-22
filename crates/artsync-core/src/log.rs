//! The log of a run (see `doc/spec/05-ausfuehrung-und-sicherheit.md`, "Log").
//!
//! While the run is in progress, every event is appended as a line of JSON to
//! `<date>_<time>_<job>.jsonl`. Nothing is buffered, so whatever ends the process, the
//! file contains what was done up to then. At the end, an HTML page with the same name is
//! created from it. If that did not happen, the next run of the job makes up for it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use artsync_config::Job;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use rustix::fs::FlockOperation;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::exec::{Event, Problem, Report, RunStatus};
use crate::hooks::HookResult;
use crate::log_html;
use crate::names::{show, visible};
use crate::plan::{Action, Plan, PlanItem};
use crate::saved::TargetScan;

/// The log of the current run.
#[derive(Debug)]
pub struct RunLog {
    jsonl: PathBuf,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// Locked while the run is in progress.
    file: File,
    last_sync: Instant,
    /// The first error and the number of lines that were lost.
    error: Option<(String, u64)>,
    /// The last line may be incomplete.
    torn: bool,
}

/// A crash of the whole system costs at most this much of the log.
const SYNC_INTERVAL: Duration = Duration::from_secs(10);

const STAMP: &str = "%Y-%m-%d_%H%M%S";
const STAMP_LEN: usize = "2026-12-21_153000".len();

impl RunLog {
    /// Creates the log of a run. The plan follows as soon as there is one.
    pub fn create(dir: &Path, job_file: &Path, job_id: &str, job: &Job) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let now = Timestamp::now();
        let base = format!(
            "{}_{}",
            now.to_zoned_datetime(TimeZone::system()).strftime(STAMP),
            file_name_part(job_id)
        );
        let mut n = 1;
        let (jsonl, file) = loop {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            let path = dir.join(format!("{base}{suffix}.jsonl"));
            // The names of private files are nobody else's business.
            let mut options = OpenOptions::new();
            options.append(true).create_new(true).mode(0o600);
            match options.open(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                r => break (path, r?),
            }
        };
        // Not every filesystem supports locks; without them, another run of the same job
        // could only render the page a little early.
        let _ = rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive);
        let log = Self {
            jsonl,
            state: Mutex::new(State {
                file,
                last_sync: Instant::now(),
                error: None,
                torn: false,
            }),
        };
        log.start(job_file, job_id, job, now).inspect_err(|_| {
            let _ = fs::remove_file(&log.jsonl);
        })?;
        Ok(log)
    }

    fn start(&self, job_file: &Path, job_id: &str, job: &Job, now: Timestamp) -> io::Result<()> {
        let mut m = event("start");
        m.insert("format_version".into(), 1.into());
        m.insert("artsync".into(), env!("CARGO_PKG_VERSION").into());
        put_path(&mut m, "job_file", job_file);
        m.insert("job_id".into(), job_id.into());
        m.insert("job_name".into(), job.name.as_str().into());
        put_path(&mut m, "source", &job.source);
        put_path(&mut m, "target", &job.target);
        put(&mut m, "started", &now);
        self.write(m)
    }

    /// Writes down what is planned.
    pub fn plan(&self, plan: &Plan) -> io::Result<()> {
        let mut m = event("plan");
        put(&mut m, "source_device", &plan.source_device);
        put(&mut m, "target_device", &plan.target_device);
        put(&mut m, "delete_mode", &plan.delete_mode);
        put(&mut m, "scan", &plan.scan);
        put(&mut m, "write_mode", &plan.write_mode.to_string());
        put(&mut m, "target_scan", &plan.target_scan.to_string());
        let deviations: Vec<_> = plan.deviations.iter().map(|p| show(p)).collect();
        put(&mut m, "deviations", &deviations);
        put(&mut m, "fast_mode", &(plan.target_scan != TargetScan::Full));
        let scan = plan.scan.as_ref().map(ToString::to_string);
        put(&mut m, "scan_text", &scan);
        put(&mut m, "planned", &plan.summary);
        let notes: Vec<String> = plan.warnings.iter().map(ToString::to_string).collect();
        put(&mut m, "notes", &notes);
        let mut lines = line(m);
        for e in &plan.errors {
            let name = if e.starts_with("source:") {
                "failed"
            } else {
                "warning"
            };
            lines.extend(line(problem(name, &Problem::new(Path::new(""), e.clone()))));
        }
        for i in &plan.items {
            let (name, why) = match &i.action {
                Action::Skip(reason) => ("skipped", reason.to_string()),
                Action::Conflict(why) => ("conflict", why.clone()),
                _ => continue,
            };
            let mut m = item(name, i);
            m.insert("message".into(), why.into());
            lines.extend(line(m));
        }
        self.write_bytes(lines)
    }

    pub fn hook(&self, h: &HookResult) -> io::Result<()> {
        let mut m = event("hook");
        put(&mut m, "phase", &h.phase);
        put(&mut m, "command", &visible(&h.command));
        put(&mut m, "ok", &h.is_ok());
        put(&mut m, "message", &h.outcome.to_string());
        put(&mut m, "duration_ms", &(h.duration.as_millis() as u64));
        put(&mut m, "output", &h.output);
        put(&mut m, "shortened", &h.shortened);
        self.write(m)
    }

    /// Where the complete log is, also during the run.
    pub fn path(&self) -> &Path {
        &self.jsonl
    }

    /// Writes down an event. Only the first error is returned; the run goes on, and
    /// `finish` reports how much is missing.
    pub fn event(&self, e: &Event<'_>) -> io::Result<()> {
        let m = match e {
            Event::Done(i) => item("done", i),
            Event::Postponed(i) => item("postponed", i),
            Event::Failed(p) => problem("failed", p),
            Event::Warning(p) => problem("warning", p),
            Event::Paused(why) => {
                let mut m = event("paused");
                m.insert("message".into(), why.to_string().into());
                m
            }
            Event::Resumed => event("resumed"),
            Event::Note(text) => {
                let mut m = event("note");
                m.insert("message".into(), (*text).into());
                m
            }
            Event::VersionsIn(p) => path_event("versions_in", p),
            Event::TempRemoved(p) => path_event("temp_removed", p),
            Event::VersionsExpired(p) => path_event("versions_expired", p),
        };
        self.write(m)
    }

    fn write(&self, m: Map<String, Value>) -> io::Result<()> {
        self.write_bytes(line(m))
    }

    fn write_bytes(&self, mut bytes: Vec<u8>) -> io::Result<()> {
        let mut s = self.state.lock().expect("no panic while holding the lock");
        if s.torn {
            bytes.insert(0, b'\n');
        }
        let r = s.file.write_all(&bytes);
        s.torn = r.is_err();
        if let Err(e) = r {
            if let Some((_, lost)) = &mut s.error {
                *lost += 1;
                return Ok(());
            }
            s.error = Some((e.to_string(), 1));
            return Err(e);
        }
        if s.last_sync.elapsed() > SYNC_INTERVAL {
            // An error is reported at the end.
            let _ = s.file.sync_data();
            s.last_sync = Instant::now();
        }
        Ok(())
    }

    /// Removes the log of a run that did not start.
    pub fn discard(self) {
        let _ = fs::remove_file(&self.jsonl);
    }

    /// Completes the log of a run that did not start although commands were executed.
    pub fn finish_not_started(self, reasons: &[String]) -> PathBuf {
        let mut m = event("end");
        put(&mut m, "status", &"not_started");
        put(&mut m, "reason", &reasons.join("; "));
        // Without the end, the page says that the run was interrupted.
        let _ = self.write(m);
        log_html::render(&self.jsonl).unwrap_or(self.jsonl)
    }

    /// Completes the log and returns the file to read, or `None` if the run was successful
    /// and `keep_successful` is not set. Problems with the log become warnings of the run.
    pub fn finish(self, report: &mut Report, keep_successful: bool) -> Option<PathBuf> {
        let warn = |report: &mut Report, message: String| {
            report.warnings.push(Problem::new(Path::new(""), message));
        };
        let error = self
            .state
            .lock()
            .expect("no panic while holding the lock")
            .error
            .take();
        if let Some((e, lost)) = error {
            let text = format!("the log is incomplete, {lost} entries are missing: {e}");
            let _ = self.write(problem(
                "warning",
                &Problem::new(Path::new(""), text.clone()),
            ));
            warn(report, text);
        }
        let mut m = event("end");
        put(&mut m, "duration_ms", &(report.duration.as_millis() as u64));
        put(&mut m, "waited_ms", &(report.waited.as_millis() as u64));
        put(&mut m, "paused_ms", &(report.paused.as_millis() as u64));
        put(&mut m, "status", &report.status());
        put(
            &mut m,
            "reason",
            &report.aborted.as_ref().map(ToString::to_string),
        );
        put(&mut m, "done", &report.done);
        put(&mut m, "errors", &report.failures.len());
        put(&mut m, "warnings", &report.warnings.len());
        put(&mut m, "conflicts", &report.conflicts);
        put(&mut m, "postponed", &report.deletions_postponed);
        put(&mut m, "verified", &report.verified);
        put(&mut m, "owner_skipped", &report.owner_skipped);
        let written = self.write(m).and_then(|()| {
            let s = self.state.lock().expect("no panic while holding the lock");
            s.file.sync_data()
        });
        if let Err(e) = written {
            warn(
                report,
                format!("the end of the log could not be written: {e}"),
            );
        }
        if report.status() == RunStatus::Success && !keep_successful {
            if let Err(e) = fs::remove_file(&self.jsonl) {
                warn(report, format!("removing the log: {e}"));
            }
            return None;
        }
        match log_html::render(&self.jsonl) {
            Ok(html) => Some(html),
            Err(e) => {
                warn(report, format!("creating the HTML log: {e}"));
                Some(self.jsonl)
            }
        }
    }
}

/// Looks after the earlier logs of a job: creates missing pages of interrupted runs and
/// removes logs older than `keep_days` (0 = keep all). Other files, including the logs of
/// other jobs, are not touched.
pub fn tidy(dir: &Path, job_file: &Path, keep_days: u32) -> io::Result<()> {
    let now = Timestamp::now();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let path = e.path();
        if !e.file_type()?.is_file() || !is_log_name(&path) {
            continue;
        }
        // The file name is made for reading; what counts is the first line.
        let Some(started) = started_by(&path, job_file) else {
            continue;
        };
        let age = now.duration_since(started);
        if keep_days > 0 && age > SignedDuration::from_hours(24 * i64::from(keep_days)) {
            let html = path.with_extension("html");
            match fs::remove_file(&html) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => fs::remove_file(&path)?,
            }
        } else if !path.with_extension("html").exists() && !in_use(&path) {
            log_html::render(&path)?;
        }
    }
    Ok(())
}

/// A log in the log directory.
#[derive(Debug, Clone)]
pub struct LogInfo {
    /// The page or, if there is none, the `.jsonl` file.
    pub file: PathBuf,
    pub job_file: PathBuf,
    pub job_id: String,
    pub job_name: String,
    pub started: Timestamp,
    /// As in the page; `running` if the run is still in progress.
    pub status: String,
}

/// All logs in a directory, in no particular order. Other files are ignored.
pub fn list(dir: &Path) -> io::Result<Vec<LogInfo>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    let mut out = Vec::new();
    for e in entries {
        let path = e?.path();
        if is_log_name(&path)
            && let Some(info) = info(&path)
        {
            out.push(info);
        }
    }
    Ok(out)
}

fn info(path: &Path) -> Option<LogInfo> {
    let start = first_line(path)?;
    let text = |key: &str| Some(start[key].as_str()?.to_owned());
    let end = last_line(path).filter(|v| v["event"] == "end");
    let status = match &end {
        Some(v) => v["status"].as_str()?.to_owned(),
        None if in_use(path) => "running".into(),
        None => "interrupted".into(),
    };
    let html = path.with_extension("html");
    Some(LogInfo {
        file: if html.exists() { html } else { path.to_owned() },
        job_file: text("job_file")?.into(),
        job_id: text("job_id")?,
        job_name: text("job_name")?,
        started: text("started")?.parse().ok()?,
        status,
    })
}

/// The first line, if it is the beginning of a log.
fn first_line(path: &Path) -> Option<Value> {
    let mut first = Vec::new();
    BufReader::new(File::open(path).ok()?)
        .read_until(b'\n', &mut first)
        .ok()?;
    let v: Value = serde_json::from_slice(&first).ok()?;
    (v["event"] == "start").then_some(v)
}

fn last_line(path: &Path) -> Option<Value> {
    /// The end of a run is much shorter.
    const TAIL: u64 = 64 << 10;
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    let line = data.trim_ascii_end().rsplit(|&b| b == b'\n').next()?;
    serde_json::from_slice(line).ok()
}

/// Something in a log that deserves attention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedProblem {
    /// `error`, `warning`, `conflict` or `command`.
    pub kind: &'static str,
    pub serious: bool,
    pub text: String,
}

/// Errors, warnings, conflicts and failed commands from a log (either of its two files).
pub fn problems(file: &Path) -> io::Result<Vec<LoggedProblem>> {
    let mut out = Vec::new();
    for line in BufReader::new(File::open(file.with_extension("jsonl"))?).split(b'\n') {
        // The last line may be incomplete.
        let Ok(v) = serde_json::from_slice::<Value>(&line?) else {
            continue;
        };
        let (kind, serious) = match v["event"].as_str() {
            Some("failed") => ("error", true),
            Some("conflict") => ("conflict", true),
            Some("warning") => ("warning", false),
            Some("hook") if v["ok"] == false => ("command", true),
            Some("end") if v["status"] == "not_started" => ("not started", true),
            _ => continue,
        };
        let mut text = String::new();
        if let Some(p) = shown_path(&v, "path").filter(|p| !p.is_empty()) {
            text = format!("{p}: ");
        }
        if let Some(c) = v["command"].as_str() {
            text = format!("{c}: ");
        }
        text += v["message"].as_str().or(v["reason"].as_str()).unwrap_or("");
        out.push(LoggedProblem {
            kind,
            serious,
            text,
        });
    }
    Ok(out)
}

/// `<date>_<time>_<job>.jsonl`
fn is_log_name(path: &Path) -> bool {
    let stamp = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".jsonl"))
        .and_then(|n| n.split_at_checked(STAMP_LEN));
    stamp.is_some_and(|(stamp, rest)| {
        rest.starts_with('_') && jiff::civil::DateTime::strptime(STAMP, stamp).is_ok()
    })
}

/// When the run was started, if it is a log of this job.
fn started_by(path: &Path, job_file: &Path) -> Option<Timestamp> {
    let v = first_line(path)?;
    let mut expected = Map::new();
    put_path(&mut expected, "job_file", job_file);
    let same = ["job_file", "job_file_hex"]
        .iter()
        .all(|k| v.get(k) == expected.get(*k));
    if !same {
        return None;
    }
    v["started"].as_str()?.parse().ok()
}

fn in_use(path: &Path) -> bool {
    File::open(path).is_ok_and(|f| {
        matches!(
            rustix::fs::flock(&f, FlockOperation::NonBlockingLockShared),
            Err(rustix::io::Errno::WOULDBLOCK)
        )
    })
}

/// Makes the ID of a job (`group/job`) part of a file name.
fn file_name_part(id: &str) -> String {
    // A file name has at most 255 bytes.
    const MAX: usize = 180;
    let mut out = String::new();
    for c in id.chars() {
        let c = if c == '/' || c.is_control() { '_' } else { c };
        if out.len() + c.len_utf8() > MAX {
            break;
        }
        out.push(c);
    }
    out
}

fn event(name: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("event".into(), name.into());
    put(&mut m, "time", &Timestamp::now());
    m
}

fn path_event(name: &str, path: &Path) -> Map<String, Value> {
    let mut m = event(name);
    put_path(&mut m, "path", path);
    m
}

fn item(name: &str, i: &PlanItem) -> Map<String, Value> {
    let mut m = path_event(name, &i.rel_path);
    if !matches!(i.action, Action::Skip(_) | Action::Conflict(_)) {
        put(&mut m, "action", &i.action);
    }
    let kind = match &i.kind {
        crate::Kind::File => "file",
        crate::Kind::Dir => "dir",
        crate::Kind::Symlink { target } => {
            put_path(&mut m, "link_target", target);
            "symlink"
        }
        crate::Kind::Other => "other",
    };
    m.insert("kind".into(), kind.into());
    m.insert("bytes".into(), i.bytes.into());
    if let Some(from) = &i.rename_from {
        put_path(&mut m, "rename_from", from);
    }
    if let Some(to) = &i.link_to {
        put_path(&mut m, "link_to", to);
    }
    if let crate::DiffKind::Differs(r) = i.diff {
        put(&mut m, "reasons", &r);
    }
    m
}

fn problem(name: &str, p: &Problem) -> Map<String, Value> {
    let mut m = path_event(name, &p.rel_path);
    if let Some(a) = &p.action {
        put(&mut m, "action", a);
    }
    if let Some(e) = p.errno {
        m.insert("errno".into(), e.into());
    }
    m.insert("message".into(), p.message.as_str().into());
    m
}

fn put(m: &mut Map<String, Value>, key: &str, value: &impl Serialize) {
    m.insert(key.into(), json!(value));
}

/// JSON strings cannot contain arbitrary bytes. If the path is not valid UTF-8, `<key>`
/// is only for reading and `<key>_hex` contains the exact bytes.
fn put_path(m: &mut Map<String, Value>, key: &str, path: &Path) {
    if let Some(s) = path.to_str() {
        m.insert(key.into(), s.into());
    } else {
        m.insert(key.into(), show(path).into());
        let bytes = path.as_os_str().as_bytes();
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        m.insert(format!("{key}_hex"), hex.into());
    }
}

/// The path as it is shown, from a line of the log.
pub(crate) fn shown_path(v: &Value, key: &str) -> Option<String> {
    let s = v.get(key)?.as_str()?;
    Some(if v.get(format!("{key}_hex")).is_some() {
        s.to_owned()
    } else {
        show(Path::new(s))
    })
}

fn line(m: Map<String, Value>) -> Vec<u8> {
    let mut s = Value::Object(m).to_string().into_bytes();
    s.push(b'\n');
    s
}
