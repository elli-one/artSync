//! Starts jobs when they are due or their device is connected, and reports what happened.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use artsync_config::{
    JobEntry, JobTree, Notifications, OnConnect, config_signature, load_settings, load_tree,
};
use artsync_core::RunStatus;
use artsync_core::engine::{Series, Start};
use artsync_core::exec::{PauseReason, Report};
use artsync_core::format::human_bytes;
use artsync_core::mounts::{Mounts, target_problem};
use artsync_core::names::visible;
use artsync_core::schedule::{Handled, group_key};
use artsync_core::task::{Done, Origin, Phase, Task};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::server::Service;

const TICK: Duration = Duration::from_secs(2);
/// A longer time between two ticks means that the computer was asleep.
const ASLEEP: SignedDuration = SignedDuration::from_secs(30);
/// How long a question waits for an answer after the window was closed.
const NO_ANSWER: Duration = Duration::from_secs(60);
/// How long results are kept without a window that shows them.
const KEEP: Duration = Duration::from_secs(60 * 60);

/// A message on the desktop.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notice {
    pub title: String,
    pub text: String,
    pub is_problem: bool,
    /// Offer to run these jobs.
    pub run: Vec<PathBuf>,
}

pub type Notifier = Box<dyn Fn(Notice) + Send>;

pub struct Scheduler {
    service: Arc<Service>,
    notifier: Notifier,
    tree: JobTree,
    signature: Option<u64>,
    handled: Handled,
    /// When the service was started or the computer woke up.
    awake: Timestamp,
    last_tick: Timestamp,
    devices: Devices,
    done: HashMap<u64, Instant>,
    /// Since when there is a question and nobody who could answer.
    alone: HashMap<u64, Instant>,
    paused: HashSet<u64>,
}

/// All commands that the user has approved in the jobs themselves.
pub fn unattended(jobs: &[&JobEntry], parallel: bool, origin: Origin) -> Series {
    let approved: BTreeMap<_, _> = jobs
        .iter()
        .filter_map(|e| {
            let a = e.job.automation.approved_commands.clone()?;
            Some((e.path.clone(), a))
        })
        .collect();
    Series {
        files: jobs.iter().map(|e| e.path.clone()).collect(),
        ask: false,
        approved,
        parallel,
        origin,
    }
}

impl Scheduler {
    pub fn new(service: Arc<Service>, notifier: Notifier) -> Self {
        let now = Timestamp::now();
        Self {
            handled: Handled::load(&service.paths.schedule_file()),
            service,
            notifier,
            tree: JobTree::default(),
            signature: None,
            awake: now,
            last_tick: now,
            devices: Devices::default(),
            done: HashMap::new(),
            alone: HashMap::new(),
            paused: HashSet::new(),
        }
    }

    /// Works until the service is stopped.
    pub fn run(mut self) {
        let mut revision = 0;
        let mut next = Instant::now();
        while !self.service.is_quitting() {
            if next <= Instant::now() {
                next = Instant::now() + TICK;
                self.tick(Timestamp::now(), &TimeZone::system(), &Mounts::read());
            }
            self.report();
            let left = next.saturating_duration_since(Instant::now());
            revision = self.service.changes.wait(revision, left);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn tick(&mut self, now: Timestamp, tz: &TimeZone, mounts: &Mounts) {
        if now.duration_since(self.last_tick) > ASLEEP {
            self.awake = now;
        }
        self.last_tick = now;
        let signature = config_signature(&self.service.paths);
        if self.signature != Some(signature) {
            self.signature = Some(signature);
            self.tree = load_tree(&self.service.paths.jobs_dir());
        }
        let mut series = self.due(now, tz);
        series.extend(self.connected(mounts));
        for s in series {
            self.start(s);
        }
    }

    fn start(&self, mut s: Series) {
        // A job that is already running is not started again; its result comes anyway.
        let tasks = self.service.engine.tasks();
        let is_running = |f: &PathBuf| {
            let real = std::fs::canonicalize(f).unwrap_or_else(|_| f.clone());
            let mut active = tasks.iter().filter(|t| !t.dry_run && t.is_active());
            active.any(|t| t.job.file == real && t.phase() != Phase::Asking)
        };
        s.files.retain(|f| !is_running(f));
        let errors = match self.service.start(Start::Series(s)) {
            Ok(s) => s.errors,
            Err(e) => vec![e],
        };
        for e in errors {
            self.problem("A job was not started".into(), e);
        }
    }

    fn setting(&self) -> Notifications {
        load_settings(&self.service.paths.settings_file())
            .unwrap_or_default()
            .notifications
    }

    fn problem(&self, title: String, text: String) {
        eprintln!("{title}: {text}");
        if self.setting() != Notifications::Never {
            (self.notifier)(Notice {
                title,
                text,
                is_problem: true,
                ..Notice::default()
            });
        }
    }

    fn due(&mut self, now: Timestamp, tz: &TimeZone) -> Vec<Series> {
        let before = self.handled.clone();
        let mut known = HashSet::new();
        let mut series = Vec::new();
        let jobs = || self.tree.jobs.iter().filter(|e| e.job.enabled);
        for e in jobs() {
            let Some(s) = &e.job.automation.schedule else {
                continue;
            };
            let key = e.path.to_string_lossy().into_owned();
            if self.handled.check(&key, s, now, self.awake, tz) {
                series.push(unattended(&[e], false, Origin::Schedule));
            }
            known.insert(key);
        }
        for (group, options) in &self.tree.groups {
            let Some(s) = options
                .schedule
                .as_ref()
                .filter(|s| s.validate().is_empty())
            else {
                continue;
            };
            let key = group_key(&self.service.paths.jobs_dir(), group);
            if self.handled.check(&key, s, now, self.awake, tz) {
                let jobs: Vec<_> = jobs().filter(|e| e.group.starts_with(group)).collect();
                series.push(unattended(&jobs, !options.run_sequential, Origin::Schedule));
            }
            known.insert(key);
        }
        // Disabled jobs too: otherwise, they would catch up everything when enabled again.
        self.handled.retain(|k| known.contains(k));
        // Saved first: rather once too few than again and again.
        if self.handled != before
            && let Err(e) = self.handled.save(&self.service.paths.schedule_file())
        {
            eprintln!(
                "writing {}: {e}",
                self.service.paths.schedule_file().display()
            );
        }
        series
    }

    fn connected(&mut self, mounts: &Mounts) -> Vec<Series> {
        let wanted =
            |e: &&JobEntry| e.job.enabled && e.job.automation.on_connect != OnConnect::Nothing;
        let jobs: Vec<_> = self.tree.jobs.iter().filter(wanted).collect();
        self.devices
            .0
            .retain(|p, _| jobs.iter().any(|e| e.path == *p));
        // By device, so that there is only one question.
        let mut ask: BTreeMap<String, Vec<&JobEntry>> = BTreeMap::new();
        let mut run: BTreeMap<String, Vec<&JobEntry>> = BTreeMap::new();
        for e in jobs {
            let now = target_problem(&e.job, mounts).is_none();
            if !self.devices.step(&e.path, now) {
                continue;
            }
            let device = e.job.target_device.as_ref();
            let device = device.map_or(String::new(), |d| d.fs_uuid.trim().to_lowercase());
            let list = match e.job.automation.on_connect {
                OnConnect::Run => &mut run,
                _ => &mut ask,
            };
            list.entry(device).or_default().push(e);
        }
        for jobs in ask.into_values() {
            let names: Vec<_> = jobs.iter().map(|e| visible(&e.job.name)).collect();
            (self.notifier)(Notice {
                title: "Backup device connected".into(),
                text: format!("Run now? {}", names.join(", ")),
                is_problem: false,
                run: jobs.iter().map(|e| e.path.clone()).collect(),
            });
        }
        run.into_values()
            .map(|jobs| unattended(&jobs, false, Origin::Connected))
            .collect()
    }

    /// Reports results, and gives up what nobody answers.
    pub fn report(&mut self) {
        let has_clients = self.service.has_clients();
        let tasks = self.service.engine.tasks();
        for t in tasks.iter().filter(|t| !t.dry_run) {
            let phase = t.phase();
            if phase == Phase::Done && !self.done.contains_key(&t.id) {
                self.done.insert(t.id, Instant::now());
                // Who looks at a window sees the end of a run they started there.
                if (t.unattended || !has_clients) && !self.service.is_quitting() {
                    self.report_end(t);
                }
            }
            if phase == Phase::Asking && !has_clients {
                let since = *self.alone.entry(t.id).or_insert_with(Instant::now);
                if since.elapsed() > NO_ANSWER && !t.is_stopping() {
                    t.stop();
                }
            } else {
                self.alone.remove(&t.id);
            }
            let full = match &t.state().paused {
                Some(why @ PauseReason::TargetFull { .. }) => Some(why.to_string()),
                _ => None,
            };
            match full {
                None => {
                    self.paused.remove(&t.id);
                }
                Some(why) => {
                    if !has_clients && self.paused.insert(t.id) {
                        self.problem(format!("{} is paused", visible(&t.job.job.name)), why);
                    }
                }
            }
        }
        for t in tasks.iter().filter(|t| t.dry_run && !t.is_active()) {
            self.done.entry(t.id).or_insert_with(Instant::now);
        }
        if !has_clients {
            let done = &self.done;
            self.service
                .engine
                .retain(|t| done.get(&t.id).is_none_or(|since| since.elapsed() < KEEP));
        }
        let ids: HashSet<u64> = tasks.iter().map(|t| t.id).collect();
        self.done.retain(|id, _| ids.contains(id));
        self.alone.retain(|id, _| ids.contains(id));
        self.paused.retain(|id| ids.contains(id));
    }

    fn report_end(&self, t: &Task) {
        let Some((is_problem, title, text)) = end_of(t) else {
            return;
        };
        if is_problem {
            return self.problem(title, text);
        }
        println!("{title}: {text}");
        if self.setting() == Notifications::All {
            (self.notifier)(Notice {
                title,
                text,
                ..Notice::default()
            });
        }
    }
}

/// How a run ended: whether that is a problem, title and text. `None` if the user has
/// stopped it before anything happened.
fn end_of(t: &Task) -> Option<(bool, String, String)> {
    let name = visible(&t.job.job.name);
    match t.state().done.as_ref()? {
        Done::Compared => None,
        Done::NotStarted(why) if t.is_stopping() || why.is_empty() => None,
        Done::NotStarted(why) => Some((true, format!("{name} was not started"), why.join("; "))),
        Done::Failed(e) => Some((true, format!("{name} failed"), e.clone())),
        Done::Finished { report, .. } => {
            let is_problem = report.status() != RunStatus::Success;
            let title = match report.status() {
                RunStatus::Success => format!("{name}: success"),
                RunStatus::Warnings => format!("{name}: done with warnings"),
                RunStatus::Failed => format!("{name}: some entries failed"),
                RunStatus::Aborted => format!("{name} was aborted"),
            };
            let by_user = t.is_stopping() && report.aborted.is_some();
            (!by_user).then(|| (is_problem, title, summary(report)))
        }
    }
}

fn summary(r: &Report) -> String {
    let d = &r.done;
    let mut parts = Vec::new();
    if let Some(why) = &r.aborted {
        parts.push(why.to_string());
    }
    if let Some(p) = r.failures.first().or(r.warnings.first()) {
        let more = r.failures.len() + r.warnings.len() - 1;
        let more = if more == 0 {
            String::new()
        } else {
            format!(" (and {more} more)")
        };
        parts.push(visible(&format!("{p}{more}")));
    }
    let copied = d.copy_new.count + d.overwrite.count;
    if copied > 0 {
        let bytes = d.copy_new.bytes + d.overwrite.bytes;
        parts.push(format!("{copied} copied ({})", human_bytes(bytes)));
    }
    if d.deletions() > 0 {
        parts.push(format!("{} deleted", d.deletions()));
    }
    if parts.is_empty() {
        parts.push("nothing to do".into());
    }
    parts.join("\n")
}

/// Recognizes that a target was connected while the service was running.
#[derive(Default)]
struct Devices(HashMap<PathBuf, Seen>);

struct Seen {
    connected: bool,
    /// Connected since this many ticks, but not reported yet.
    new: u8,
}

impl Devices {
    fn step(&mut self, job: &std::path::Path, now: bool) -> bool {
        let Some(s) = self.0.get_mut(job) else {
            let seen = Seen {
                connected: now,
                new: 0,
            };
            self.0.insert(job.to_owned(), seen);
            return false;
        };
        if !now {
            *s = Seen {
                connected: false,
                new: 0,
            };
            return false;
        }
        if s.connected {
            return false;
        }
        // It may disappear again while it is being mounted.
        s.new += 1;
        s.connected = s.new >= 2;
        s.connected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artsync_config::{
        Automation, Job, Paths, Schedule, TargetDevice, When, job_file, save_job,
    };
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;

    struct Fixture {
        dir: tempfile::TempDir,
        service: Arc<Service>,
        scheduler: Scheduler,
        notices: Arc<Mutex<Vec<Notice>>>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths {
                home: Some(dir.path().into()),
                config_dir: dir.path().join("config"),
                state_dir: dir.path().join("state"),
                data_dir: dir.path().join("data"),
                runtime_dir: None,
            };
            let service = Service::new(paths).unwrap().unwrap();
            let notices = Arc::<Mutex<Vec<Notice>>>::default();
            let n = Arc::clone(&notices);
            let notifier = Box::new(move |x| n.lock().unwrap().push(x));
            let mut scheduler = Scheduler::new(Arc::clone(&service), notifier);
            scheduler.last_tick = at("05T10:00");
            scheduler.awake = at("05T10:00");
            Self {
                dir,
                service,
                scheduler,
                notices,
            }
        }

        fn job(&self, group: &[&str], name: &str, change: impl FnOnce(&mut Job)) -> PathBuf {
            let dir = self.dir.path().join(name);
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::create_dir_all(dir.join("dst")).unwrap();
            fs::write(dir.join("src/a"), "a").unwrap();
            let mut job = Job::new(name, dir.join("src"), dir.join("dst"));
            change(&mut job);
            let group: Vec<_> = group.iter().map(|g| (*g).to_owned()).collect();
            let file = job_file(&self.service.paths.jobs_dir(), &group, name);
            save_job(&file, &job).unwrap();
            file
        }

        fn copied(&self, name: &str) -> bool {
            self.dir.path().join(name).join("dst/a").exists()
        }

        /// Ticks at this time and waits until everything that was started is done.
        fn tick(&mut self, now: &str, mounts: &Mounts) -> Vec<Notice> {
            // No standby in between.
            self.scheduler.last_tick = at(now);
            self.scheduler.tick(at(now), &TimeZone::UTC, mounts);
            let start = Instant::now();
            while self.service.engine.is_running() {
                assert!(start.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(5));
            }
            self.scheduler.report();
            std::mem::take(&mut *self.notices.lock().unwrap())
        }
    }

    fn at(t: &str) -> Timestamp {
        format!("2026-01-{t}Z").parse().unwrap()
    }

    fn daily(time: &str) -> Schedule {
        Schedule::new(When::Day {
            at: vec![time.parse().unwrap()],
            weekdays: Vec::new(),
        })
    }

    #[test]
    fn jobs_run_when_they_are_due() {
        let mut f = Fixture::new();
        let mounts = Mounts::read();
        f.job(&[], "a", |j| j.automation.schedule = Some(daily("12:00")));
        f.job(&[], "off", |j| {
            j.enabled = false;
            j.automation.schedule = Some(daily("12:00"));
        });
        f.job(&["G", "H"], "b", |j| j.hooks.post = vec!["true".into()]);
        f.job(&["G"], "c", |_| {});
        artsync_config::change_group(&f.service.paths.jobs_dir(), &["G".into()], |g| {
            g.schedule = Some(daily("13:00"));
        })
        .unwrap();
        assert!(f.tick("05T11:59", &mounts).is_empty());
        assert!(f.service.engine.tasks().is_empty());
        assert!(f.tick("05T12:00", &mounts).is_empty());
        assert!(f.copied("a") && !f.copied("off") && !f.copied("c"));
        let notices = f.tick("05T13:00", &mounts);
        // The commands were not approved.
        assert!(f.copied("c") && !f.copied("b"));
        assert_eq!(notices.len(), 1);
        assert!(notices[0].is_problem && notices[0].title.starts_with("b was not started"));
        // A new service knows what was already done.
        assert_eq!(
            Handled::load(&f.service.paths.schedule_file()),
            f.scheduler.handled
        );
        let before = f.service.engine.tasks().len();
        f.tick("05T13:01", &mounts);
        assert_eq!(f.service.engine.tasks().len(), before);
    }

    #[test]
    fn approved_commands_and_all_notifications() {
        let mut f = Fixture::new();
        let mounts = Mounts::read();
        f.job(&[], "a", |j| {
            j.hooks.pre = vec!["true".into()];
            j.automation.schedule = Some(daily("12:00"));
            j.automation.approved_commands = Some(j.hooks.fingerprint());
        });
        let settings = r#"{"notifications": "all"}"#;
        fs::write(f.service.paths.settings_file(), settings).unwrap();
        f.tick("05T11:00", &mounts);
        let notices = f.tick("05T12:00", &mounts);
        assert!(f.copied("a"));
        assert_eq!(notices.len(), 1);
        assert!(!notices[0].is_problem);
        assert_eq!(notices[0].text, "1 copied (1 B)");
    }

    #[test]
    fn a_connected_device() {
        let mut d = Devices::default();
        let p = Path::new("x");
        let mut steps = |s: &[bool]| s.iter().map(|now| d.step(p, *now)).collect::<Vec<_>>();
        // Already there when the service was started.
        assert_eq!(steps(&[true, true, true]), [false; 3]);
        assert_eq!(
            steps(&[false, true, false, true, true, true]),
            [false, false, false, false, true, false]
        );
    }

    #[test]
    fn connecting_asks_or_runs() {
        let mut f = Fixture::new();
        // The device that the temporary directory is on.
        let Some(id) = Mounts::read().device_id(f.dir.path()) else {
            return;
        };
        let Some(uuid) = id.strip_prefix("uuid:") else {
            // E.g. tmpfs
            return;
        };
        let automatic = |on_connect| Automation {
            on_connect,
            ..Automation::default()
        };
        let device = TargetDevice {
            fs_uuid: uuid.to_owned(),
        };
        let ask = f.job(&[], "ask", |j| {
            j.automation = automatic(OnConnect::Ask);
            j.target_device = Some(device.clone());
        });
        f.job(&[], "run", |j| {
            j.automation = automatic(OnConnect::Run);
            j.target_device = Some(device.clone());
        });
        let (none, all) = (Mounts::default(), Mounts::read());
        f.tick("05T10:00", &none);
        assert!(f.tick("05T10:00", &all).is_empty());
        let notices = f.tick("05T10:00", &all);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].run, [ask]);
        assert!(f.copied("run") && !f.copied("ask"));
    }
}
