//! Compares and runs jobs in the background. Every job has a [`Task`], whose state the
//! views show; questions are answered with [`Task::answer`].

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use artsync_config::Hooks;
use artsync_core::exec::{Event, PauseReason, Report};
use artsync_core::hooks::HookPhase;
use artsync_core::names::{show, visible};
use artsync_core::plan::{PlanError, plan_job};
use artsync_core::safety::blockers;
use artsync_core::scan::{ScanControl, ScanError};
use artsync_core::session::{
    self, AnyError, Env, ExecuteFn, Frontend, JobRef, NotStarted, Note, Outcome, ScanFn,
};
use artsync_core::{Allow, Plan, RunControl, RunError, history};
use eframe::egui;

/// A plan that is older is not executed: too much may have changed in the target since.
const PLAN_VALID: Duration = Duration::from_secs(10 * 60);
/// More messages are only counted; the log contains them.
const MAX_MESSAGES: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Queued,
    /// Commands of the job.
    Commands,
    Scanning,
    /// Waits for an answer.
    Asking,
    Running,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

pub struct Message {
    pub level: Level,
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum Question {
    /// Execute these commands?
    Hooks(Hooks),
    /// Execute the plan of the task?
    Plan,
}

pub enum Answer {
    Cancel,
    /// Execute the commands?
    Hooks(bool),
    Plan(Choice),
}

/// What the user decided about a plan.
#[derive(Clone, Default)]
pub struct Choice {
    /// Entries that are left out, one element per item of the plan.
    pub left_out: Vec<bool>,
    pub allow: Allow,
}

pub enum Done {
    Compared,
    NotStarted(Vec<String>),
    Failed(String),
    Finished {
        report: Box<Report>,
        log: Option<PathBuf>,
    },
}

pub struct State {
    pub phase: Phase,
    pub scan: Option<Arc<ScanControl>>,
    pub run: Option<Arc<RunControl>>,
    pub plan: Option<Arc<Plan>>,
    /// When the scan for the plan began.
    planned: Option<jiff::Timestamp>,
    pub question: Option<Question>,
    answer: Option<Answer>,
    pub messages: Vec<Message>,
    /// Further messages that were not kept.
    pub more_messages: usize,
    pub paused: Option<PauseReason>,
    rate: Rate,
    pub done: Option<Done>,
}

/// Speed during the last seconds.
#[derive(Default)]
struct Rate(VecDeque<(Instant, u64)>);

impl Rate {
    fn add(&mut self, bytes: u64) -> f64 {
        const WINDOW: Duration = Duration::from_secs(15);
        let now = Instant::now();
        let is_new = |(t, _): &(Instant, u64)| now - *t > Duration::from_millis(200);
        if self.0.back().is_none_or(is_new) {
            self.0.push_back((now, bytes));
        }
        while self.0.len() > 2 && now - self.0[0].0 > WINDOW {
            self.0.pop_front();
        }
        let (t, first) = self.0[0];
        let secs = (now - t).as_secs_f64();
        if secs < 0.5 {
            0.0
        } else {
            bytes.saturating_sub(first) as f64 / secs
        }
    }
}

pub struct Task {
    pub job: JobRef,
    /// Only compares source and target.
    pub dry_run: bool,
    pub delete_first: bool,
    cancel: Arc<AtomicBool>,
    /// In contrast to `cancel`, this is not reset for the commands at the end.
    stopped: AtomicBool,
    state: Mutex<State>,
    answered: Condvar,
    ctx: egui::Context,
}

/// Progress of a run.
pub struct Progress {
    pub items: u64,
    pub items_total: u64,
    pub bytes: u64,
    pub bytes_total: u64,
    /// Bytes per second.
    pub rate: f64,
    pub current: PathBuf,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let part = |a: u64, b: u64| if b == 0 { 1.0 } else { a as f64 / b as f64 };
        // Small files take time, too, which the bytes do not show.
        let items = part(self.items, self.items_total);
        let f = if self.bytes_total == 0 {
            items
        } else {
            0.8 * part(self.bytes, self.bytes_total) + 0.2 * items
        };
        f.clamp(0.0, 1.0) as f32
    }

    pub fn left(&self) -> Option<Duration> {
        let bytes = self.bytes_total.saturating_sub(self.bytes);
        (bytes > 0 && self.rate >= 1.0).then(|| Duration::from_secs_f64(bytes as f64 / self.rate))
    }
}

impl Task {
    pub fn new(job: JobRef, dry_run: bool, delete_first: bool, ctx: &egui::Context) -> Arc<Self> {
        Arc::new(Self {
            job,
            dry_run,
            delete_first,
            cancel: Arc::default(),
            stopped: AtomicBool::new(false),
            state: Mutex::new(State {
                phase: Phase::Queued,
                scan: None,
                run: None,
                plan: None,
                planned: None,
                question: None,
                answer: None,
                messages: Vec::new(),
                more_messages: 0,
                paused: None,
                rate: Rate::default(),
                done: None,
            }),
            answered: Condvar::new(),
            ctx: ctx.clone(),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        // A panic is reported as the result of the task; its state is still readable.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn phase(&self) -> Phase {
        self.state().phase
    }

    pub fn is_active(&self) -> bool {
        self.phase() != Phase::Done
    }

    pub fn is_stopping(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// Ends the task as soon as possible. The commands at the end are still executed; if
    /// one of them is running, it is cancelled.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.cancel.store(true, Ordering::Relaxed);
        self.answered.notify_all();
    }

    pub fn answer(&self, a: Answer) {
        let mut s = self.state();
        if s.question.is_some() {
            s.answer = Some(a);
            s.question = None;
        }
        drop(s);
        self.answered.notify_all();
    }

    pub fn pause(&self, pause: bool) {
        if let Some(c) = &self.state().run {
            c.pause.store(pause, Ordering::Relaxed);
        }
    }

    pub fn progress(&self) -> Option<Progress> {
        let mut s = self.state();
        let (plan, run) = (s.plan.clone()?, s.run.clone()?);
        let sum = &plan.summary;
        let bytes = run.bytes_done.load(Ordering::Relaxed);
        let is_paused = run.pause.load(Ordering::Relaxed);
        if is_paused {
            s.rate = Rate::default();
        }
        Some(Progress {
            items: run.items_done.load(Ordering::Relaxed),
            items_total: plan.items.len() as u64 - sum.skip.count - sum.conflict.count,
            bytes,
            bytes_total: sum.copy_new.bytes + sum.overwrite.bytes,
            rate: s.rate.add(bytes),
            current: run.current.lock().map(|c| c.clone()).unwrap_or_default(),
        })
    }

    fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state());
        self.ctx.request_repaint();
    }

    fn message(&self, level: Level, text: String) {
        self.set(|s| {
            if s.messages.len() < MAX_MESSAGES {
                s.messages.push(Message { level, text });
            } else {
                s.more_messages += 1;
            }
        });
    }

    fn ask(&self, q: Question) -> Answer {
        self.set(|s| {
            s.phase = Phase::Asking;
            s.answer = None;
            s.question = Some(q);
        });
        let mut s = self.state();
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                s.question = None;
                return Answer::Cancel;
            }
            if let Some(a) = s.answer.take() {
                return a;
            }
            // `stop` does not hold the lock, so its notification may get lost.
            let wait = Duration::from_millis(200);
            let r = self.answered.wait_timeout(s, wait);
            s = r.unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// The result of comparing, if it can still be executed.
    pub fn prepared(&self, choice: Choice) -> Option<Prepared> {
        let s = self.state();
        Some(Prepared {
            plan: Arc::clone(s.plan.as_ref()?),
            planned: s.planned?,
            job: self.job.clone(),
            choice,
        })
    }

    fn compare(&self, env: &Env) -> Done {
        let control = Arc::new(ScanControl {
            cancel: Arc::clone(&self.cancel),
            ..ScanControl::default()
        });
        let started = jiff::Timestamp::now();
        self.set(|s| {
            s.phase = Phase::Scanning;
            s.scan = Some(Arc::clone(&control));
        });
        let mut opts = self.job.plan_options(&env.paths);
        opts.delete_first = self.delete_first;
        match plan_job(&self.job.id, &self.job.job, &opts, &control) {
            Ok(p) => {
                self.set(|s| {
                    s.plan = Some(Arc::new(p));
                    s.planned = Some(started);
                });
                Done::Compared
            }
            Err(
                PlanError::Source(ScanError::Cancelled) | PlanError::Target(ScanError::Cancelled),
            ) => Done::NotStarted(Vec::new()),
            Err(e) => Done::Failed(session::with_causes(&e)),
        }
    }

    fn run(&self, env: &Env, options: &Options) -> Done {
        let mut opts = self.job.plan_options(&env.paths);
        opts.delete_first = self.delete_first;
        let front = Front {
            task: self,
            env,
            options,
        };
        let allow = Allow::default();
        match session::run(env, &self.job, &opts, allow, &self.cancel, &front) {
            Ok(Outcome::NotStarted(why)) => Done::NotStarted(why),
            Ok(Outcome::Finished { report, log, .. }) => Done::Finished { report, log },
            Err(e) => Done::Failed(session::with_causes(&*e)),
        }
    }
}

/// A plan that the user has already seen and confirmed.
pub struct Prepared {
    plan: Arc<Plan>,
    planned: jiff::Timestamp,
    job: JobRef,
    choice: Choice,
}

impl Prepared {
    /// Why source and target have to be compared again.
    fn outdated(&self, job: &JobRef, env: &Env, hooks_executed: bool) -> Option<&'static str> {
        let age = jiff::Timestamp::now().duration_since(self.planned);
        if hooks_executed && !job.job.hooks.pre.is_empty() {
            return Some("the commands of the job may have changed something");
        }
        if job.job != self.job.job {
            return Some("the job was changed");
        }
        if age.is_negative() || age.unsigned_abs() > PLAN_VALID {
            return Some("the comparison is too old");
        }
        // Also by other jobs, and by `artsync` on the command line.
        let changed = |r: &history::Record| {
            let ended = r.started + jiff::SignedDuration::from_millis(r.duration_ms as i64);
            ended >= self.planned
                && (r.target.starts_with(&job.job.target) || job.job.target.starts_with(&r.target))
        };
        match history::all_runs(&env.paths.history_file()) {
            Ok(runs) if !runs.iter().any(changed) => None,
            _ => Some("the target was changed by another run"),
        }
    }
}

/// How to run a job.
pub enum Options {
    /// Ask before executing the plan, unless the user has already seen it.
    Ask(Option<Box<Prepared>>),
    /// Never ask. Whatever violates a safety rule is not executed.
    Unattended { allow_hooks: bool },
}

struct Front<'a> {
    task: &'a Task,
    env: &'a Env,
    options: &'a Options,
}

impl Front<'_> {
    fn prepared(&self) -> Option<&Prepared> {
        match self.options {
            Options::Ask(p) => p.as_deref(),
            Options::Unattended { .. } => None,
        }
    }
}

impl Frontend for Front<'_> {
    fn note(&self, n: Note<'_>) {
        let t = self.task;
        match n {
            Note::Command(phase, c) => {
                t.set(|s| s.phase = Phase::Commands);
                let when = match phase {
                    HookPhase::Pre => "before the scan",
                    HookPhase::Post => "after the run",
                };
                t.message(Level::Info, format!("command {when}: {}", visible(c)));
            }
            Note::Output(line) => t.message(Level::Info, format!("  | {line}")),
            Note::CommandFailed(r) => {
                t.message(Level::Error, format!("command failed: {}", r.outcome));
            }
            // Part of the result.
            Note::NotStarted(_) => {}
            Note::Log(p) => t.message(Level::Info, format!("log: {}", show(p))),
            Note::Info(text) => t.message(Level::Info, text.into()),
            Note::Warning(text) => t.message(Level::Warning, text.into()),
            Note::Error(text) => t.message(Level::Error, text.into()),
        }
    }

    fn confirm_hooks(&self, hooks: &Hooks) -> Result<Result<bool, NotStarted>, AnyError> {
        if let Options::Unattended { allow_hooks } = self.options {
            return Ok(if *allow_hooks {
                Ok(true)
            } else {
                Err(vec![
                    "the job contains commands, which were not allowed".into(),
                ])
            });
        }
        Ok(match self.task.ask(Question::Hooks(hooks.clone())) {
            Answer::Hooks(execute) => Ok(execute),
            _ => Err(vec!["the commands were declined".into()]),
        })
    }

    fn plan(&self, control: ScanControl, scan: ScanFn<'_>) -> Result<Plan, PlanError> {
        let t = self.task;
        // Commands that were executed are among the messages.
        let hooks_executed = !t.state().messages.is_empty();
        if let Some(p) = self.prepared() {
            match p.outdated(&t.job, self.env, hooks_executed) {
                None => return Ok((*p.plan).clone()),
                Some(why) => t.message(Level::Info, format!("compared again, because {why}")),
            }
        }
        let control = Arc::new(control);
        t.set(|s| {
            s.phase = Phase::Scanning;
            s.scan = Some(Arc::clone(&control));
            s.planned = Some(jiff::Timestamp::now());
        });
        scan(&control)
    }

    fn confirm(
        &self,
        plan: &mut Plan,
        allow: &mut Allow,
    ) -> Result<Result<(), NotStarted>, AnyError> {
        let t = self.task;
        // Set by `plan` if it had to compare again.
        let compared_again = t.state().planned.is_some();
        let choice = match self.options {
            Options::Ask(Some(p)) if !compared_again => p.choice.clone(),
            _ => {
                t.set(|s| s.plan = Some(Arc::new(plan.clone())));
                let problems = blockers(plan, allow);
                if let Options::Unattended { .. } = self.options {
                    return Ok(if problems.is_empty() {
                        Ok(())
                    } else {
                        Err(problems)
                    });
                }
                if problems.is_empty() && !plan.summary.has_changes() {
                    return Ok(Ok(()));
                }
                match t.ask(Question::Plan) {
                    Answer::Plan(c) => c,
                    _ => return Ok(Err(Vec::new())),
                }
            }
        };
        if choice.left_out.len() == plan.items.len() {
            plan.leave_out(&choice.left_out);
        } else if !choice.left_out.is_empty() {
            return Err("the selection does not belong to this plan".into());
        }
        *allow = choice.allow;
        let problems = blockers(plan, allow);
        if !problems.is_empty() {
            return Ok(Err(problems));
        }
        Ok(Ok(()))
    }

    fn is_attended(&self) -> bool {
        matches!(self.options, Options::Ask(_))
    }

    fn execute(
        &self,
        plan: &Plan,
        control: RunControl,
        run: ExecuteFn<'_>,
    ) -> Result<Report, RunError> {
        let t = self.task;
        let control = Arc::new(control);
        t.set(|s| {
            s.plan = Some(Arc::new(plan.clone()));
            s.run = Some(Arc::clone(&control));
            s.phase = Phase::Running;
        });
        run(&control, &|e| match e {
            Event::Failed(p) => t.message(Level::Error, visible(&p.to_string())),
            Event::Warning(p) => t.message(Level::Warning, visible(&p.to_string())),
            Event::Note(text) => t.message(Level::Info, visible(text)),
            Event::Paused(why) => {
                if *why != PauseReason::User {
                    t.message(Level::Warning, format!("paused: {why}"));
                }
                t.set(|s| s.paused = Some(why.clone()));
            }
            Event::Resumed => t.set(|s| s.paused = None),
            _ => {}
        })
    }
}

/// Starts a thread that processes the tasks one after the other. `options` is called with
/// the index of each task.
pub fn start(
    tasks: Vec<Arc<Task>>,
    env: Env,
    mut options: impl FnMut() -> Options + Send + 'static,
) {
    std::thread::spawn(move || {
        for t in &tasks {
            let done = if t.is_stopping() {
                Done::NotStarted(Vec::new())
            } else {
                let work = || {
                    if t.dry_run {
                        t.compare(&env)
                    } else {
                        t.run(&env, &options())
                    }
                };
                catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
                    Done::Failed(
                        "internal error; the target is consistent, please report this".into(),
                    )
                })
            };
            t.set(|s| {
                s.phase = Phase::Done;
                s.question = None;
                s.paused = None;
                s.done = Some(done);
            });
        }
    });
}
