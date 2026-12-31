//! The jobs, their last runs and whether their targets are connected. Read again in the
//! background as soon as something changes, also by other programs.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artsync_config::{
    JobEntry, JobTree, OnConnect, Paths, Schedule, config_signature, load_settings, load_tree,
};
use artsync_core::RunStatus;
use artsync_core::history::{self, Record};
use artsync_core::mounts::{Mounts, target_problem};
use artsync_core::schedule::{Handled, group_key};
use artsync_core::session::Env;
use eframe::egui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    Connected,
    Missing(String),
}

#[derive(Debug, Clone)]
pub struct NextRun {
    pub at: jiff::Timestamp,
    pub schedule: String,
    /// The group whose schedule it is.
    pub group: Option<String>,
}

#[derive(Default)]
pub struct Data {
    pub tree: JobTree,
    /// By canonical path of the job file.
    pub last_runs: HashMap<PathBuf, Record>,
    /// When the last run started that copied everything. By canonical path of the job file.
    pub last_good: HashMap<PathBuf, jiff::Timestamp>,
    /// By path of the job file as in `tree`.
    pub targets: HashMap<PathBuf, TargetState>,
    /// By path of the job file as in `tree`.
    pub next_runs: HashMap<PathBuf, NextRun>,
    pub env: Option<Env>,
    pub error: Option<String>,
}

impl Data {
    pub fn load(paths: &Paths) -> Self {
        let tree = load_tree(&paths.jobs_dir());
        let mounts = Mounts::read();
        let targets = tree
            .jobs
            .iter()
            .map(|e| {
                let state = target_problem(&e.job, &mounts)
                    .map_or(TargetState::Connected, TargetState::Missing);
                (e.path.clone(), state)
            })
            .collect();
        let env = load_settings(&paths.settings_file())
            .map_err(|e| e.to_string())
            .and_then(|s| Env::new(paths.clone(), s));
        let (runs, history_error) = match history::all_runs(&paths.history_file()) {
            Ok(r) => (r, None),
            Err(e) => (Vec::new(), Some(format!("reading the history: {e}"))),
        };
        let is_good = |r: &&Record| matches!(r.status, RunStatus::Success | RunStatus::Warnings);
        let good = runs.iter().filter(is_good);
        let last_good = good.map(|r| (r.job_file.clone(), r.started)).collect();
        let last_runs = runs.into_iter().map(|r| (r.job_file.clone(), r)).collect();
        let (env, error) = match env {
            Ok(e) => (Some(e), history_error),
            Err(e) => (None, Some(e)),
        };
        Self {
            next_runs: next_runs(paths, &tree),
            tree,
            last_runs,
            last_good,
            targets,
            env,
            error,
        }
    }

    /// Is there anything that only the service does?
    pub fn needs_service(&self) -> bool {
        !self.next_runs.is_empty()
            || self
                .tree
                .jobs
                .iter()
                .any(|e| e.job.enabled && e.job.automation.on_connect != OnConnect::Nothing)
    }

    pub fn last_run(&self, file: &Path) -> Option<&Record> {
        of_job(&self.last_runs, file)
    }

    /// `None` if the last backup of a job is recent enough, or nobody wants to know.
    pub fn outdated(&self, e: &JobEntry, now: jiff::Timestamp) -> Option<Outdated> {
        let default = self.env.as_ref().map(|e| e.settings.clone());
        let default = default.unwrap_or_default().outdated_days;
        let limit = self.tree.outdated_days(&e.group, default)?;
        if !e.job.enabled {
            return None;
        }
        let good = of_job(&self.last_good, &e.path);
        Outdated::new(good.map(|t| now.duration_since(*t)), limit)
    }
}

fn of_job<'a, T>(all: &'a HashMap<PathBuf, T>, file: &Path) -> Option<&'a T> {
    all.get(file)
        .or_else(|| all.get(&std::fs::canonicalize(file).ok()?))
}

/// The last successful run of a job was too long ago.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outdated {
    /// Since the last successful run; `None` if there was none.
    pub days: Option<i64>,
    /// More than twice as long as allowed.
    pub is_long: bool,
    /// The number of days that is allowed.
    pub limit: u32,
}

impl Outdated {
    fn new(age: Option<jiff::SignedDuration>, limit: u32) -> Option<Self> {
        let allowed = jiff::SignedDuration::from_hours(24 * i64::from(limit));
        if age.is_some_and(|a| a <= allowed) {
            return None;
        }
        Some(Self {
            days: age.map(|a| a.as_hours() / 24),
            is_long: age.is_some_and(|a| a > allowed + allowed),
            limit,
        })
    }
}

/// The next time each job is due, by its own schedule or that of a group.
fn next_runs(paths: &Paths, tree: &JobTree) -> HashMap<PathBuf, NextRun> {
    let handled = Handled::load(&paths.schedule_file());
    let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
    let next = |key: &str, s: &Schedule, group: Option<String>| {
        let at = handled.next(key, s, &now)?.timestamp();
        Some(NextRun {
            at,
            schedule: s.to_string(),
            group,
        })
    };
    let groups: Vec<_> = tree
        .groups
        .iter()
        .filter_map(|(path, o)| {
            let s = o.schedule.as_ref().filter(|s| s.validate().is_empty())?;
            let key = group_key(&paths.jobs_dir(), path);
            Some((path, next(&key, s, Some(path.join("/")))?))
        })
        .collect();
    let jobs = tree.jobs.iter().filter(|e| e.job.enabled);
    jobs.filter_map(|e| {
        let own = e.job.automation.schedule.as_ref();
        let own = own.and_then(|s| next(&e.path.to_string_lossy(), s, None));
        let of_groups = groups.iter().filter(|(g, _)| e.group.starts_with(g));
        let all = of_groups.map(|(_, n)| n.clone()).chain(own);
        Some((e.path.clone(), all.min_by_key(|n| n.at)?))
    })
    .collect()
}

/// Reads the data in the background.
pub struct Watcher {
    latest: Arc<Mutex<Option<Data>>>,
    wake: Sender<()>,
}

impl Watcher {
    pub fn start(paths: Paths, ctx: egui::Context) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let (wake, woken) = channel();
        let slot = Arc::clone(&latest);
        std::thread::spawn(move || watch(&paths, &ctx, &slot, &woken));
        Self { latest, wake }
    }

    /// Reads everything again now.
    pub fn refresh(&self) {
        let _ = self.wake.send(());
    }

    pub fn take(&self) -> Option<Data> {
        self.latest.lock().ok()?.take()
    }
}

fn watch(paths: &Paths, ctx: &egui::Context, slot: &Mutex<Option<Data>>, woken: &Receiver<()>) {
    // The first data was read before the window appeared.
    let mut known = signature(paths);
    loop {
        let forced = match woken.recv_timeout(Duration::from_secs(2)) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let now = signature(paths);
        if forced || now != known {
            known = now;
            if let Ok(mut s) = slot.lock() {
                *s = Some(Data::load(paths));
            }
            ctx.request_repaint();
        }
    }
}

fn signature(paths: &Paths) -> u64 {
    let mut h = DefaultHasher::new();
    config_signature(paths).hash(&mut h);
    for p in [paths.history_file(), paths.schedule_file()] {
        if let Ok(m) = p.metadata() {
            (m.len(), m.modified().ok()).hash(&mut h);
        }
    }
    std::fs::read("/proc/self/mountinfo").ok().hash(&mut h);
    // The next runs also change with time.
    (jiff::Timestamp::now().as_second() / 60).hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_outdated() {
        let hours = |h| Some(jiff::SignedDuration::from_hours(h));
        let of = |h: i64| Outdated::new(hours(h), 7).map(|o| (o.days.unwrap(), o.is_long));
        assert_eq!(of(0), None);
        // The clock was wrong.
        assert_eq!(of(-500), None);
        assert_eq!(of(7 * 24), None);
        assert_eq!(of(7 * 24 + 1), Some((7, false)));
        assert_eq!(of(14 * 24), Some((14, false)));
        assert_eq!(of(14 * 24 + 1), Some((14, true)));
        let never = Outdated::new(None, 7).unwrap();
        assert_eq!((never.days, never.is_long), (None, false));
        assert!(Outdated::new(hours(1), u32::MAX).is_none());
    }
}
