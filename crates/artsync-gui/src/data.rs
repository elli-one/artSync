//! The jobs, their last runs and whether their targets are connected. Read again in the
//! background as soon as something changes, also by other programs.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artsync_config::{Job, JobTree, Paths, load_settings, load_tree, normalize};
use artsync_core::history::{self, Record};
use artsync_core::mounts::Mounts;
use artsync_core::session::Env;
use eframe::egui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    Connected,
    Missing(String),
}

#[derive(Default)]
pub struct Data {
    pub tree: JobTree,
    /// By canonical path of the job file.
    pub last_runs: HashMap<PathBuf, Record>,
    /// By path of the job file as in `tree`.
    pub targets: HashMap<PathBuf, TargetState>,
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
            .map(|e| (e.path.clone(), target_state(&e.job, &mounts)))
            .collect();
        let env = load_settings(&paths.settings_file())
            .map_err(|e| e.to_string())
            .and_then(|s| Env::new(paths.clone(), s));
        let (last_runs, history_error) = match history::last_runs(&paths.history_file()) {
            Ok(r) => (r, None),
            Err(e) => (HashMap::new(), Some(format!("reading the history: {e}"))),
        };
        let (env, error) = match env {
            Ok(e) => (Some(e), history_error),
            Err(e) => (None, Some(e)),
        };
        Self {
            tree,
            last_runs,
            targets,
            env,
            error,
        }
    }

    pub fn last_run(&self, file: &Path) -> Option<&Record> {
        self.last_runs
            .get(file)
            .or_else(|| self.last_runs.get(&std::fs::canonicalize(file).ok()?))
    }
}

/// Only looks at the list of mounts: this neither wakes up a disk nor waits for a server.
fn target_state(job: &Job, mounts: &Mounts) -> TargetState {
    let target = normalize(&job.target);
    if let Some(p) = mounts.missing_mount(&target) {
        return TargetState::Missing(format!("nothing is mounted at {}", p.display()));
    }
    let wrong = job.target_device.as_ref().is_some_and(|d| {
        let expected = format!("uuid:{}", d.fs_uuid.trim());
        mounts
            .device_id(&target)
            .is_none_or(|id| !id.eq_ignore_ascii_case(&expected))
    });
    if wrong {
        TargetState::Missing("the target is on another device than the one given in the job".into())
    } else {
        TargetState::Connected
    }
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
    let mut dirs = vec![paths.jobs_dir()];
    let stat = |p: &Path, h: &mut DefaultHasher| {
        if let Ok(m) = p.metadata() {
            (m.len(), m.modified().ok()).hash(h);
        }
    };
    while let Some(d) = dirs.pop() {
        let entries = std::fs::read_dir(&d).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|e| e.path()).collect();
        names.sort();
        for p in names {
            p.hash(&mut h);
            if p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                dirs.push(p);
            } else {
                stat(&p, &mut h);
            }
        }
    }
    stat(&paths.settings_file(), &mut h);
    stat(&paths.history_file(), &mut h);
    std::fs::read("/proc/self/mountinfo").ok().hash(&mut h);
    h.finish()
}
