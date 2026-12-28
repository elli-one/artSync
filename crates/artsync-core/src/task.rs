//! A job that is compared or run in the background. Its state can be shown at any time;
//! questions are answered with [`Task::answer`]. A task may also be the mirror of one in
//! another process, see [`Snapshot`].

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use artsync_config::Hooks;
use serde::{Deserialize, Serialize};

use crate::exec::{Event, PauseReason, Report, RunControl, RunError};
use crate::history;
use crate::hooks::HookPhase;
use crate::names::{show, visible};
use crate::plan::{Plan, PlanError, plan_job};
use crate::queue::Place;
use crate::safety::{Allow, blockers};
use crate::scan::{ScanControl, ScanError};

use crate::session::{
    self, AnyError, Env, ExecuteFn, Frontend, JobRef, NotStarted, Note, Outcome, ScanFn,
};
use crate::target::available_space;

/// Called whenever something changed that could be shown.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// A plan that is older is not executed: too much may have changed in the target since.
const PLAN_VALID: Duration = Duration::from_secs(10 * 60);
/// More messages are only counted; the log contains them.
const MAX_MESSAGES: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub level: Level,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Question {
    /// Execute these commands?
    Hooks(Hooks),
    /// Execute the plan of the task?
    Plan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Answer {
    Cancel,
    /// Execute the commands?
    Hooks(bool),
    Plan(Choice),
}

/// What the user decided about a plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Choice {
    /// Entries that are left out, one element per item of the plan.
    pub left_out: Vec<bool>,
    pub allow: Allow,
    /// Delete surplus entries before copying, see [`Plan::put_deletions_first`].
    pub delete_first: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// Changes with every new plan; 0 without a plan.
    pub plan_version: u64,
    /// When the scan for the plan began.
    planned: Option<jiff::Timestamp>,
    pub question: Option<Question>,
    /// How many there were.
    questions: u64,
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

/// What can be done with a task from outside.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    Stop,
    Pause(bool),
    Answer(Answer),
    /// Nobody is going to look at the plan any more.
    Discard,
}

/// Passes a command on to the original of a mirrored task.
pub type Forward = Box<dyn Fn(Command) + Send + Sync>;

/// Who wanted a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    User,
    Schedule,
    /// The target device was connected.
    Connected,
}

pub struct Task {
    /// Unique also among processes; later tasks have higher ones.
    pub id: u64,
    pub job: JobRef,
    /// Only compares source and target.
    pub dry_run: bool,
    pub delete_first: bool,
    pub origin: Origin,
    /// Nobody is asked anything.
    pub unattended: bool,
    cancel: Arc<AtomicBool>,
    /// In contrast to `cancel`, this is not reset for the commands at the end.
    stopped: AtomicBool,
    /// The plan is not needed after the end.
    discarded: AtomicBool,
    state: Mutex<State>,
    answered: Condvar,
    notify: Notify,
    remote: Option<Forward>,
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
    /// All entries are done, but the run is not: the device is still writing, or the result
    /// is being stored.
    pub is_finishing: bool,
}

impl Progress {
    /// Never 1: a run that is complete is no longer in progress.
    pub fn fraction(&self) -> f32 {
        let part = |a: u64, b: u64| if b == 0 { 1.0 } else { a as f64 / b as f64 };
        // Small files take time, too, which the bytes do not show.
        let items = part(self.items, self.items_total);
        let f = if self.bytes_total == 0 {
            items
        } else {
            0.8 * part(self.bytes, self.bytes_total) + 0.2 * items
        };
        f.clamp(0.0, 0.99) as f32
    }

    pub fn percent(&self) -> u32 {
        (self.fraction() * 100.0) as u32
    }

    pub fn left(&self) -> Option<Duration> {
        let bytes = self.bytes_total.saturating_sub(self.bytes);
        (bytes > 0 && self.rate >= 1.0).then(|| Duration::from_secs_f64(bytes as f64 / self.rate))
    }
}

impl Task {
    pub fn new(
        job: JobRef,
        dry_run: bool,
        delete_first: bool,
        origin: Origin,
        unattended: bool,
        notify: Notify,
    ) -> Self {
        Self {
            id: next_id(),
            job,
            dry_run,
            delete_first,
            origin,
            unattended,
            cancel: Arc::default(),
            stopped: AtomicBool::new(false),
            discarded: AtomicBool::new(false),
            state: Mutex::new(State {
                phase: Phase::Queued,
                scan: None,
                run: None,
                plan: None,
                plan_version: 0,
                planned: None,
                question: None,
                questions: 0,
                answer: None,
                messages: Vec::new(),
                more_messages: 0,
                paused: None,
                rate: Rate::default(),
                done: None,
            }),
            answered: Condvar::new(),
            notify,
            remote: None,
        }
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
        if let Some(send) = &self.remote {
            return send(Command::Stop);
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.answered.notify_all();
    }

    pub fn is_discarded(&self) -> bool {
        self.discarded.load(Ordering::Relaxed)
    }

    /// Ends a comparison or a run that has not begun to change anything, and releases the
    /// memory of the plan, which may be large. A run in progress goes on and does so later.
    pub fn discard(&self) {
        self.discarded.store(true, Ordering::Relaxed);
        let phase = self.phase();
        if self.dry_run || phase == Phase::Asking {
            self.stopped.store(true, Ordering::Relaxed);
        }
        if let Some(send) = &self.remote {
            send(Command::Discard);
        } else if self.is_stopping() {
            self.stop();
        }
        let mut s = self.state();
        if s.phase == Phase::Done {
            s.plan = None;
        }
    }

    pub fn answer(&self, a: Answer) {
        let mut s = self.state();
        if s.question.is_some() {
            s.question = None;
            if let Some(send) = &self.remote {
                return send(Command::Answer(a));
            }
            s.answer = Some(a);
        }
        drop(s);
        self.answered.notify_all();
    }

    pub fn pause(&self, pause: bool) {
        if let Some(send) = &self.remote {
            return send(Command::Pause(pause));
        }
        if let Some(c) = &self.state().run {
            c.pause.store(pause, Ordering::Relaxed);
        }
    }

    pub fn command(&self, c: Command) {
        match c {
            Command::Stop => self.stop(),
            Command::Pause(p) => self.pause(p),
            Command::Answer(a) => self.answer(a),
            Command::Discard => self.discard(),
        }
    }

    /// Everything is done, but the device is still writing. This cannot be interrupted.
    pub fn is_syncing(&self) -> bool {
        let s = self.state();
        s.phase == Phase::Running
            && (s.run.as_ref()).is_some_and(|r| r.syncing.load(Ordering::Relaxed))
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
        let items = run.items_done.load(Ordering::Relaxed);
        let items_total = plan.items.len() as u64 - sum.skip.count - sum.conflict.count;
        Some(Progress {
            items,
            items_total,
            is_finishing: items >= items_total || run.syncing.load(Ordering::Relaxed),
            bytes,
            bytes_total: sum.copy_new.bytes + sum.overwrite.bytes,
            rate: s.rate.add(bytes),
            current: run.current.lock().map(|c| c.clone()).unwrap_or_default(),
        })
    }

    fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state());
        (self.notify)();
    }

    fn set_plan(&self, plan: Plan) {
        self.set(|s| {
            s.plan = Some(Arc::new(plan));
            s.plan_version += 1;
        });
    }

    pub(crate) fn message(&self, level: Level, text: String) {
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
            s.questions += 1;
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
                self.set_plan(p);
                self.set(|s| s.planned = Some(started));
                Done::Compared
            }
            Err(
                PlanError::Source(ScanError::Cancelled) | PlanError::Target(ScanError::Cancelled),
            ) => Done::NotStarted(Vec::new()),
            Err(e) => Done::Failed(session::with_causes(&e)),
        }
    }

    fn run(&self, env: &Env, options: &Options, place: &Place) -> Done {
        if !place.wait(|| self.is_stopping()) {
            return Done::NotStarted(Vec::new());
        }
        let mut opts = self.job.plan_options(&env.paths);
        opts.delete_first = self.delete_first;
        let front = Front {
            task: self,
            env,
            options,
            place,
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
    /// Ask only if a safety rule is violated or the job has commands that are not approved.
    Direct {
        /// [`Hooks::fingerprint`] of the commands that may be executed.
        approved: Option<String>,
    },
    /// Ask before executing the plan, unless the user has already seen it.
    Ask(Option<Box<Prepared>>),
    /// Never ask. Whatever violates a safety rule is not executed.
    Unattended {
        /// [`Hooks::fingerprint`] of the commands that may be executed.
        approved: Option<String>,
    },
}

struct Front<'a> {
    task: &'a Task,
    env: &'a Env,
    options: &'a Options,
    place: &'a Place,
}

impl Front<'_> {
    fn prepared(&self) -> Option<&Prepared> {
        match self.options {
            Options::Ask(p) => p.as_deref(),
            Options::Direct { .. } | Options::Unattended { .. } => None,
        }
    }

    /// Lets other jobs run until there is an answer. `None` if the task was stopped.
    fn ask(&self, q: Question) -> Option<Answer> {
        self.place.step_aside();
        let answer = self.task.ask(q);
        if matches!(answer, Answer::Cancel) {
            return Some(answer);
        }
        self.task.set(|s| s.phase = Phase::Queued);
        self.place
            .wait(|| self.task.is_stopping())
            .then_some(answer)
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
        if let Options::Unattended { approved } = self.options {
            return Ok(if approved.as_ref() == Some(&hooks.fingerprint()) {
                Ok(true)
            } else {
                Err(vec![
                    "the job contains commands that were not allowed, or that were changed \
                     since then"
                        .into(),
                ])
            });
        }
        if let Options::Direct { approved } = self.options
            && approved.as_ref() == Some(&hooks.fingerprint())
        {
            return Ok(Ok(true));
        }
        Ok(match self.ask(Question::Hooks(hooks.clone())) {
            Some(Answer::Hooks(execute)) => Ok(execute),
            Some(_) => Err(vec!["the commands were declined".into()]),
            None => Err(Vec::new()),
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
                t.set_plan(plan.clone());
                let problems = blockers(plan, allow);
                if let Options::Unattended { .. } = self.options {
                    return Ok(if problems.is_empty() {
                        Ok(())
                    } else {
                        Err(problems)
                    });
                }
                let is_direct = matches!(self.options, Options::Direct { .. });
                if problems.is_empty() && (is_direct || !plan.summary.has_changes()) {
                    return Ok(Ok(()));
                }
                match self.ask(Question::Plan) {
                    Some(Answer::Plan(c)) => c,
                    _ => return Ok(Err(Vec::new())),
                }
            }
        };
        if choice.left_out.len() == plan.items.len() {
            plan.leave_out(&choice.left_out);
        } else if !choice.left_out.is_empty() {
            return Err("the selection does not belong to this plan".into());
        }
        if choice.delete_first {
            plan.put_deletions_first();
        }
        // The user may have made space, or something else may have used it.
        if let Ok(bytes) = available_space(&plan.target) {
            plan.set_available(bytes);
        }
        *allow = choice.allow;
        let problems = blockers(plan, allow);
        if !problems.is_empty() {
            return Ok(Err(problems));
        }
        Ok(Ok(()))
    }

    fn is_attended(&self) -> bool {
        !matches!(self.options, Options::Unattended { .. })
    }

    fn execute(
        &self,
        plan: &Plan,
        control: RunControl,
        run: ExecuteFn<'_>,
    ) -> Result<Report, RunError> {
        let t = self.task;
        let control = Arc::new(control);
        t.set_plan(plan.clone());
        t.set(|s| {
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

impl Task {
    /// Compares or runs the job and waits until that is done.
    pub(crate) fn process(&self, env: &Env, options: &Options, place: Option<&Place>) {
        let work = || match place {
            _ if self.is_stopping() => Done::NotStarted(Vec::new()),
            Some(p) => self.run(env, options, p),
            None => self.compare(env),
        };
        let done = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
            Done::Failed("internal error; the target is consistent, please report this".into())
        });
        self.finish(done);
    }

    pub(crate) fn finish(&self, done: Done) {
        self.set(|s| {
            s.phase = Phase::Done;
            s.question = None;
            s.paused = None;
            s.done = Some(done);
            if self.discarded.load(Ordering::Relaxed) {
                s.plan = None;
            }
        });
    }
}

/// Time-based, so that the tasks of the GUI and those of the service can be told apart.
fn next_id() -> u64 {
    static LAST: Mutex<u64> = Mutex::new(0);
    let now = u64::try_from(jiff::Timestamp::now().as_microsecond()).unwrap_or(0);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    *last = now.max(*last + 1);
    *last
}

/// What a mirror of the task already has.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Known {
    pub messages: usize,
    pub done: bool,
}

/// The state of a task for another process. The plan, which may be large, is transferred
/// separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: u64,
    job: JobRef,
    dry_run: bool,
    delete_first: bool,
    origin: Origin,
    unattended: bool,
    stopping: bool,
    phase: Phase,
    entries_seen: Option<u64>,
    /// Compared and to be compared, in bytes.
    #[serde(default)]
    contents: (u64, u64),
    run: Option<RunSnapshot>,
    pub plan_version: u64,
    question: Option<Question>,
    questions: u64,
    /// Those from the index `first_message` on.
    messages: Vec<Message>,
    first_message: usize,
    more_messages: usize,
    paused: Option<PauseReason>,
    done: Option<Done>,
}

impl Snapshot {
    pub fn job_id(&self) -> &str {
        &self.job.id
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RunSnapshot {
    pause: bool,
    target_busy: bool,
    #[serde(default)]
    verifying: bool,
    #[serde(default)]
    syncing: bool,
    items_done: u64,
    bytes_done: u64,
    current: String,
}

impl Task {
    pub fn snapshot(&self, known: Known) -> Snapshot {
        let s = self.state();
        let first = known.messages.min(s.messages.len());
        Snapshot {
            id: self.id,
            job: self.job.clone(),
            dry_run: self.dry_run,
            delete_first: self.delete_first,
            origin: self.origin,
            unattended: self.unattended,
            stopping: self.is_stopping(),
            phase: s.phase,
            entries_seen: s
                .scan
                .as_ref()
                .map(|c| c.entries_seen.load(Ordering::Relaxed)),
            contents: s.scan.as_ref().map_or((0, 0), |c| {
                let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
                (get(&c.bytes_compared), get(&c.bytes_to_compare))
            }),
            run: s.run.as_ref().map(|c| RunSnapshot {
                pause: c.pause.load(Ordering::Relaxed),
                target_busy: c.target_busy.load(Ordering::Relaxed),
                verifying: c.verifying.load(Ordering::Relaxed),
                syncing: c.syncing.load(Ordering::Relaxed),
                items_done: c.items_done.load(Ordering::Relaxed),
                bytes_done: c.bytes_done.load(Ordering::Relaxed),
                current: c
                    .current
                    .lock()
                    .map_or(String::new(), |c| c.to_string_lossy().into_owned()),
            }),
            plan_version: s.plan_version,
            question: s.question.clone(),
            questions: s.questions,
            messages: s.messages[first..].to_vec(),
            first_message: first,
            more_messages: s.more_messages,
            paused: s.paused.clone(),
            done: if known.done { None } else { s.done.clone() },
        }
    }

    /// Creates a task that shows the state of another one. [`Self::apply`] has to follow.
    pub fn mirror(s: &Snapshot, notify: Notify, send: Forward) -> Self {
        Self {
            id: s.id,
            remote: Some(send),
            ..Self::new(
                s.job.clone(),
                s.dry_run,
                s.delete_first,
                s.origin,
                s.unattended,
                notify,
            )
        }
    }

    pub fn is_mirror(&self) -> bool {
        self.remote.is_some()
    }

    /// What [`Self::snapshot`] of the original may leave out.
    pub fn known(&self) -> Known {
        let s = self.state();
        Known {
            messages: s.messages.len(),
            done: s.done.is_some(),
        }
    }

    /// Takes over the state of the original. `plan` is the one with the version of the
    /// snapshot, if this task does not have it yet.
    pub fn apply(&self, new: Snapshot, plan: Option<Arc<Plan>>) {
        if new.stopping {
            self.stopped.store(true, Ordering::Relaxed);
        }
        self.set(|s| {
            if let Some(p) = plan {
                s.plan = Some(p);
                s.plan_version = new.plan_version;
            }
            if let Some(n) = new.entries_seen {
                let c = s.scan.get_or_insert_default();
                c.entries_seen.store(n, Ordering::Relaxed);
                c.bytes_compared.store(new.contents.0, Ordering::Relaxed);
                c.bytes_to_compare.store(new.contents.1, Ordering::Relaxed);
            }
            if let Some(r) = new.run {
                let c = s.run.get_or_insert_default();
                c.pause.store(r.pause, Ordering::Relaxed);
                c.target_busy.store(r.target_busy, Ordering::Relaxed);
                c.verifying.store(r.verifying, Ordering::Relaxed);
                c.syncing.store(r.syncing, Ordering::Relaxed);
                c.items_done.store(r.items_done, Ordering::Relaxed);
                c.bytes_done.store(r.bytes_done, Ordering::Relaxed);
                if let Ok(mut current) = c.current.lock() {
                    *current = r.current.into();
                }
            }
            // An answer that was already sent may not have arrived yet.
            if new.question.is_none() || new.questions != s.questions {
                s.question = new.question;
                s.questions = new.questions;
            }
            s.phase = new.phase;
            s.messages.truncate(new.first_message);
            s.messages.extend(new.messages);
            s.more_messages = new.more_messages;
            s.paused = new.paused;
            s.done = new.done.or(s.done.take());
            if s.done.is_some() && self.discarded.load(Ordering::Relaxed) {
                s.plan = None;
            }
        });
    }

    /// The connection to the original was lost.
    pub fn lost(&self) {
        self.message(
            Level::Error,
            "the connection to the service was lost".into(),
        );
        self.finish(Done::Failed(
            "the connection to the service was lost; the history shows how the run ended".into(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_in_progress_is_never_complete() {
        let mut p = Progress {
            items: 10,
            items_total: 10,
            bytes: 500,
            bytes_total: 500,
            rate: 0.0,
            current: PathBuf::new(),
            is_finishing: true,
        };
        assert_eq!(p.percent(), 99);
        // Files that have grown since the comparison.
        p.bytes = 900;
        assert_eq!(p.percent(), 99);
        (p.items, p.bytes) = (5, 250);
        assert_eq!(p.percent(), 50);
        (p.items_total, p.bytes_total) = (0, 0);
        assert_eq!(p.percent(), 99);
    }
}
