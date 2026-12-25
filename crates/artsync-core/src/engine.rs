//! Starts tasks and keeps the latest one of each job. The GUI has one of its own, the service
//! has one for all of its clients.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use artsync_config::{Paths, load_settings};
use serde::{Deserialize, Serialize};

use crate::mounts::Mounts;
use crate::names::visible;
use crate::queue::{Place, Queue};
use crate::session::{Env, JobRef};
use crate::storage::shared_devices;
use crate::task::{Choice, Notify, Options, Origin, Task};

pub struct Engine {
    paths: Paths,
    /// The oldest first.
    tasks: Mutex<Vec<Arc<Task>>>,
    queue: Arc<Queue>,
    notify: Notify,
}

/// What to do. Jobs are given by their files, which are read again.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Start {
    Compare {
        file: PathBuf,
        delete_first: bool,
    },
    Run {
        file: PathBuf,
        delete_first: bool,
        /// The task whose plan the user has seen, and what they decided about it.
        compared: Option<(u64, Choice)>,
    },
    /// Runs a job without showing the plan before, unless a safety rule is violated.
    Direct(PathBuf),
    Series(Series),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Series {
    pub files: Vec<PathBuf>,
    /// Ask before each run. Otherwise, whatever violates a safety rule is not executed.
    pub ask: bool,
    /// Fingerprints ([`artsync_config::Hooks::fingerprint`]) of the commands that may be executed without
    /// asking, by file.
    pub approved: BTreeMap<PathBuf, String>,
    /// Do not wait for the end of the previous job, but only for the target device.
    pub parallel: bool,
    pub origin: Origin,
}

#[derive(Default)]
pub struct Started {
    pub tasks: Vec<Arc<Task>>,
    /// Why some of the jobs were not started.
    pub errors: Vec<String>,
}

type Work = (Arc<Task>, Options);

impl Engine {
    pub fn new(paths: Paths, notify: Notify) -> Self {
        Self {
            paths,
            tasks: Mutex::default(),
            queue: Arc::default(),
            notify,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Task>>> {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The latest task of each job, the oldest first.
    pub fn tasks(&self) -> Vec<Arc<Task>> {
        self.lock().clone()
    }

    pub fn task(&self, id: u64) -> Option<Arc<Task>> {
        self.lock().iter().find(|t| t.id == id).cloned()
    }

    /// Forgets tasks that are done.
    pub fn retain(&self, keep: impl Fn(&Task) -> bool) {
        self.lock().retain(|t| t.is_active() || keep(t));
    }

    /// Stops everything.
    pub fn stop(&self) {
        for t in self.lock().iter().filter(|t| t.is_active()) {
            t.stop();
        }
    }

    /// Is something in progress that changes a target or is about to?
    pub fn is_running(&self) -> bool {
        self.lock().iter().any(|t| !t.dry_run && t.is_active())
    }

    pub fn start(&self, what: Start) -> Result<Started, String> {
        let env = load_settings(&self.paths.settings_file())
            .map_err(|e| e.to_string())
            .and_then(|s| Env::new(self.paths.clone(), s))
            .map_err(|e| format!("the settings cannot be used: {e}"))?;
        let one = |t: &Arc<Task>| Started {
            tasks: vec![Arc::clone(t)],
            errors: Vec::new(),
        };
        match what {
            Start::Compare { file, delete_first } => {
                let t = self.add(&file, true, delete_first, Origin::User, false)?;
                let started = one(&t);
                std::thread::spawn(move || t.process(&env, &Options::Ask(None), None));
                Ok(started)
            }
            Start::Run {
                file,
                delete_first,
                compared,
            } => {
                // Before the new task replaces it. Without it, the user is asked again.
                let prepared = compared
                    .and_then(|(id, choice)| self.task(id)?.prepared(choice))
                    .map(Box::new);
                let t = self.add(&file, false, delete_first, Origin::User, false)?;
                let started = one(&t);
                self.spawn(env, vec![(t, Options::Ask(prepared))]);
                Ok(started)
            }
            Start::Direct(file) => {
                let t = self.add(&file, false, false, Origin::User, false)?;
                let started = one(&t);
                let job = &t.job.job;
                let approved = job
                    .automation
                    .approves(&job.hooks)
                    .then(|| job.hooks.fingerprint());
                self.spawn(env, vec![(t, Options::Direct { approved })]);
                Ok(started)
            }
            Start::Series(s) => {
                let mut started = Started::default();
                let mut work = Vec::new();
                for f in &s.files {
                    match self.add(f, false, false, s.origin, !s.ask) {
                        Ok(t) => {
                            started.tasks.push(Arc::clone(&t));
                            let options = if s.ask {
                                Options::Ask(None)
                            } else {
                                Options::Unattended {
                                    approved: s.approved.get(f).cloned(),
                                }
                            };
                            work.push((t, options));
                        }
                        Err(e) => started.errors.push(e),
                    }
                }
                if s.parallel {
                    for w in work {
                        self.spawn(env.clone(), vec![w]);
                    }
                } else {
                    self.spawn(env, work);
                }
                Ok(started)
            }
        }
    }

    /// Creates a task that replaces the one of an earlier run.
    fn add(
        &self,
        file: &Path,
        dry_run: bool,
        delete_first: bool,
        origin: Origin,
        unattended: bool,
    ) -> Result<Arc<Task>, String> {
        let job = JobRef::load(&self.paths, file)?;
        let mut tasks = self.lock();
        if let Some(t) = tasks.iter().find(|t| t.job.file == job.file)
            && t.is_active()
        {
            // The result of a comparison is not needed any more.
            if !t.dry_run {
                return Err(format!("{} is already in progress", visible(&job.id)));
            }
            t.stop();
        }
        tasks.retain(|t| t.job.file != job.file);
        let notify = Arc::clone(&self.notify);
        let t = Task::new(job, dry_run, delete_first, origin, unattended, notify);
        let t = Arc::new(t);
        tasks.push(Arc::clone(&t));
        drop(tasks);
        (self.notify)();
        Ok(t)
    }

    /// Runs jobs one after the other in a thread.
    fn spawn(&self, env: Env, work: Vec<Work>) {
        let queue = Arc::clone(&self.queue);
        let enter = move |t: &Task, env: &Env| -> Place {
            let devices = shared_devices(&t.job.job.target, &Mounts::read());
            queue.enter(devices, &env.settings.queue)
        };
        // The first one takes its place now, so that the order is the one of the calls.
        let mut first = work.first().map(|(t, _)| enter(t, &env));
        std::thread::spawn(move || {
            for (t, options) in work {
                let place = first.take().unwrap_or_else(|| enter(&t, &env));
                t.process(&env, &options, Some(&place));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Answer, Command, Done, Phase, Question};
    use artsync_config::{Job, job_file, save_job};
    use std::fs;
    use std::time::{Duration, Instant};

    struct Fixture {
        dir: tempfile::TempDir,
        engine: Engine,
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
            let engine = Engine::new(paths, Arc::new(|| {}));
            Self { dir, engine }
        }

        fn job(&self, name: &str, change: impl FnOnce(&mut Job)) -> PathBuf {
            let dir = self.dir.path().join(name);
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::create_dir_all(dir.join("dst")).unwrap();
            fs::write(dir.join("src/a"), "a").unwrap();
            let mut job = Job::new(name, dir.join("src"), dir.join("dst"));
            change(&mut job);
            let file = job_file(&self.dir.path().join("config/jobs"), &[], name);
            save_job(&file, &job).unwrap();
            file
        }

        fn copied(&self, name: &str) -> bool {
            self.dir.path().join(name).join("dst/a").exists()
        }
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn series(files: Vec<PathBuf>, parallel: bool) -> Series {
        Series {
            files,
            ask: false,
            approved: BTreeMap::new(),
            parallel,
            origin: Origin::User,
        }
    }

    #[test]
    fn commands_need_the_right_approval() {
        let f = Fixture::new();
        let file = f.job("a", |j| j.hooks.pre = vec!["true".into()]);
        let mut s = series(vec![file.clone(), f.dir.path().join("none.json")], true);
        let started = f.engine.start(Start::Series(s.clone())).unwrap();
        assert_eq!(started.errors.len(), 1);
        let t = &started.tasks[0];
        until("refused", || !t.is_active());
        assert!(matches!(&t.state().done, Some(Done::NotStarted(w)) if w.len() == 1));
        assert!(!f.copied("a"));
        s.approved
            .insert(f.dir.path().into(), t.job.job.hooks.fingerprint());
        let t = f
            .engine
            .start(Start::Series(s.clone()))
            .unwrap()
            .tasks
            .remove(0);
        until("approved for another job", || !t.is_active());
        assert!(!f.copied("a"));
        s.approved.insert(file, t.job.job.hooks.fingerprint());
        let t = f.engine.start(Start::Series(s)).unwrap().tasks.remove(0);
        until("done", || !t.is_active());
        assert!(matches!(t.state().done, Some(Done::Finished { .. })));
        assert!(f.copied("a"));
        assert_eq!(f.engine.tasks().len(), 1);
    }

    /// While the user is asked, another job on the same device may run.
    #[test]
    fn questions_do_not_block_the_queue() {
        let f = Fixture::new();
        let (a, b) = (f.job("a", |_| {}), f.job("b", |_| {}));
        let run = |file: PathBuf| Start::Run {
            file,
            delete_first: false,
            compared: None,
        };
        let t = f.engine.start(run(a.clone())).unwrap().tasks.remove(0);
        until("asks", || t.phase() == Phase::Asking);
        assert!(f.engine.start(run(a)).is_err());
        let u = f.engine.start(Start::Series(series(vec![b], false)));
        let u = u.unwrap().tasks.remove(0);
        until("b is done", || !u.is_active());
        assert!(f.copied("b") && !f.copied("a"));
        t.answer(Answer::Plan(Choice::default()));
        until("a is done", || !t.is_active());
        assert!(f.copied("a") && !f.engine.is_running());
    }

    #[test]
    fn a_seen_plan_is_not_asked_about_again() {
        let f = Fixture::new();
        let file = f.job("a", |_| {});
        let compare = Start::Compare {
            file: file.clone(),
            delete_first: false,
        };
        let c = f.engine.start(compare).unwrap().tasks.remove(0);
        until("compared", || !c.is_active());
        let run = |id| Start::Run {
            file: file.clone(),
            delete_first: false,
            compared: Some((id, Choice::default())),
        };
        // A plan that nobody knows any more.
        let t = f.engine.start(run(c.id + 1)).unwrap().tasks.remove(0);
        until("asks", || t.phase() == Phase::Asking);
        t.answer(Answer::Cancel);
        until("cancelled", || !t.is_active());
        assert!(!f.copied("a"));
        let compare = Start::Compare {
            file: file.clone(),
            delete_first: false,
        };
        let c = f.engine.start(compare).unwrap().tasks.remove(0);
        until("compared", || !c.is_active());
        let t = f.engine.start(run(c.id)).unwrap().tasks.remove(0);
        until("done", || !t.is_active());
        assert!(f.copied("a"));
    }

    #[test]
    fn a_direct_run_only_asks_if_a_rule_is_violated() {
        let f = Fixture::new();
        let file = f.job("a", |_| {});
        let t = f.engine.start(Start::Direct(file)).unwrap().tasks.remove(0);
        until("done", || !t.is_active());
        assert!(f.copied("a"));

        // Too many deletions.
        let file = f.job("b", |_| {});
        fs::write(f.dir.path().join("b/dst/old"), "old").unwrap();
        let t = f.engine.start(Start::Direct(file)).unwrap().tasks.remove(0);
        until("asks", || t.phase() == Phase::Asking);
        assert!(matches!(t.state().question, Some(Question::Plan)));
        assert!(!f.copied("b"));
        // Nobody wants to see the plan any more.
        t.discard();
        until("ended", || !t.is_active());
        assert!(t.state().plan.is_none() && !f.copied("b"));

        // Commands that were not approved, and the same ones approved.
        let file = f.job("c", |j| j.hooks.pre = vec!["true".into()]);
        let t = f.engine.start(Start::Direct(file));
        let t = t.unwrap().tasks.remove(0);
        until("asks", || t.phase() == Phase::Asking);
        assert!(matches!(t.state().question, Some(Question::Hooks(_))));
        t.stop();
        until("ended", || !t.is_active());
        let file = f.job("c", |j| {
            j.hooks.pre = vec!["true".into()];
            j.automation.approved_commands = Some(j.hooks.fingerprint());
        });
        let t = f.engine.start(Start::Direct(file)).unwrap().tasks.remove(0);
        until("done", || !t.is_active());
        assert!(f.copied("c"));
    }

    /// Everything through JSON, as between the service and the GUI.
    #[test]
    fn mirror_of_a_task() {
        let f = Fixture::new();
        let file = f.job("a", |_| {});
        let dst = f.dir.path().join("a/dst");
        fs::write(dst.join("old"), "old").unwrap();
        let run = Start::Run {
            file,
            delete_first: false,
            compared: None,
        };
        let json = serde_json::to_string(&run).unwrap();
        let run = serde_json::from_str(&json).unwrap();
        let t = f.engine.start(run).unwrap().tasks.remove(0);
        until("asks", || t.phase() == Phase::Asking);
        let snapshot = |known| {
            let json = serde_json::to_string(&t.snapshot(known)).unwrap();
            serde_json::from_str::<crate::task::Snapshot>(&json).unwrap()
        };
        let original = Arc::clone(&t);
        let send = Box::new(move |c: Command| {
            let json = serde_json::to_string(&c).unwrap();
            original.command(serde_json::from_str(&json).unwrap());
        });
        let s = snapshot(crate::task::Known::default());
        let m = Task::mirror(&s, Arc::new(|| {}), send);
        let plan = t.state().plan.clone().unwrap();
        let mut copy = crate::Plan::receive(&plan.send().unwrap()).unwrap();
        assert_eq!(copy.items, plan.items);
        assert_eq!(copy.summary, plan.summary);
        assert_eq!(copy.space, plan.space);
        m.apply(s, Some(Arc::new(copy.clone())));
        assert!(matches!(m.state().question, Some(Question::Plan)));
        // Leaving out entries is calculated the same way on both sides.
        let left_out: Vec<bool> = plan
            .items
            .iter()
            .map(|i| i.rel_path.ends_with("a"))
            .collect();
        copy.leave_out(&left_out);
        let mut same = (*plan).clone();
        same.leave_out(&left_out);
        assert_eq!((copy.items, copy.space), (same.items, same.space));
        m.answer(Answer::Plan(Choice {
            left_out,
            allow: crate::Allow {
                deletions: Some(1),
                ..crate::Allow::default()
            },
            delete_first: false,
        }));
        until("done", || !t.is_active());
        m.apply(snapshot(m.known()), None);
        assert!(!m.is_active());
        let s = m.state();
        let Some(Done::Finished { report, .. }) = &s.done else {
            panic!("not finished");
        };
        assert_eq!(report.done.deletions(), 1);
        assert!(!f.copied("a") && !dst.join("old").exists());
    }
}
