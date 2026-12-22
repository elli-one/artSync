//! A run of a job from beginning to end: lock, commands, plan, confirmation, execution,
//! log and history. The command line and the GUI only differ in how they talk to the user
//! ([`Frontend`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use artsync_config::{Hooks, Job, Paths, Settings, load_job};
use serde::{Deserialize, Serialize};

use crate::exec::{Event, Problem, Report, RunControl, RunError, execute};
use crate::history::{self, Record};
use crate::hooks::{HookContext, HookPhase, HookResult, run_hook};
use crate::lock::TargetLock;
use crate::log::{self, RunLog};
use crate::names::visible;
use crate::plan::{Plan, PlanError, PlanOptions, SafetyWarning, plan_job};
use crate::safety::Allow;
use crate::saved;
use crate::scan::{ScanControl, ScanError};

/// Why a run did not start. Empty if the user declined.
pub type NotStarted = Vec<String>;

pub type AnyError = Box<dyn std::error::Error + Send + Sync>;

/// The same for all jobs.
#[derive(Debug, Clone)]
pub struct Env {
    pub paths: Paths,
    pub settings: Settings,
    pub logs_dir: PathBuf,
}

impl Env {
    pub fn new(paths: Paths, settings: Settings) -> Result<Self, String> {
        let logs_dir = paths.logs_dir(&settings);
        if !logs_dir.is_absolute() {
            return Err(format!(
                "logs.dir must be an absolute path: {}",
                logs_dir.display()
            ));
        }
        Ok(Self {
            paths,
            settings,
            logs_dir,
        })
    }
}

/// A job and where it comes from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRef {
    pub id: String,
    pub job: Job,
    /// Absolute path of the job file; identifies the job in the history.
    pub file: PathBuf,
}

impl JobRef {
    pub fn new(id: String, job: Job, file: &Path) -> Self {
        let file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_owned());
        Self { id, job, file }
    }

    /// Reads a job file in the job directory.
    pub fn load(paths: &Paths, file: &Path) -> Result<Self, String> {
        let job = load_job(file).map_err(|e| e.to_string())?;
        let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        let dir = paths.jobs_dir();
        let rel = file
            .strip_prefix(&dir)
            .map(Path::to_owned)
            .or_else(|_| real(file).strip_prefix(real(&dir)).map(Path::to_owned))
            .map_err(|_| format!("{} is not in {}", file.display(), dir.display()))?;
        let id = rel.with_extension("").to_string_lossy().into_owned();
        Ok(Self::new(id, job, file))
    }

    /// The options for `plan_job`, including the devices of the last run.
    pub fn plan_options(&self, paths: &Paths) -> PlanOptions {
        let last = history::last_runs(&paths.history_file())
            .ok()
            .and_then(|mut runs| runs.remove(&self.file));
        let last = last.as_ref();
        PlanOptions {
            // Only comparable as long as the paths are the same.
            last_source_device: last
                .filter(|r| r.source == self.job.source)
                .and_then(|r| r.source_device.clone()),
            last_target_device: last
                .filter(|r| r.target == self.job.target)
                .and_then(|r| r.target_device.clone()),
            saved_target: Some(
                paths
                    .targets_dir()
                    .join(saved::file_name(&self.id, &self.file)),
            ),
            ..PlanOptions::default()
        }
    }
}

/// Something to tell the user that is not an event of the execution.
#[derive(Debug)]
pub enum Note<'a> {
    /// A command of the job is started.
    Command(HookPhase, &'a str),
    /// A line of its output.
    Output(&'a str),
    CommandFailed(&'a HookResult),
    NotStarted(&'a [String]),
    /// The log of a run that did not start.
    Log(&'a Path),
    Info(&'a str),
    Warning(&'a str),
    Error(&'a str),
}

pub type ScanFn<'a> = &'a dyn Fn(&ScanControl) -> Result<Plan, PlanError>;
pub type ExecuteFn<'a> =
    &'a (dyn Fn(&RunControl, &(dyn Fn(Event<'_>) + Sync)) -> Result<Report, RunError> + Sync);

/// Talks to the user during a run.
pub trait Frontend {
    fn note(&self, note: Note<'_>);

    /// The job has commands. Returns whether to execute them.
    fn confirm_hooks(&self, hooks: &Hooks) -> Result<Result<bool, NotStarted>, AnyError>;

    /// Calls `scan`, which creates the plan, and shows the progress.
    fn plan(&self, control: ScanControl, scan: ScanFn<'_>) -> Result<Plan, PlanError> {
        scan(&control)
    }

    /// Shows the plan and asks whether to execute it. Entries may be left out with
    /// [`Plan::leave_out`].
    fn confirm(
        &self,
        plan: &mut Plan,
        allow: &mut Allow,
    ) -> Result<Result<(), NotStarted>, AnyError>;

    /// Is somebody there who can end a pause?
    fn is_attended(&self) -> bool;

    /// Calls `run`, which executes the plan, and shows the progress.
    fn execute(
        &self,
        plan: &Plan,
        control: RunControl,
        run: ExecuteFn<'_>,
    ) -> Result<Report, RunError>;
}

/// How the run ended.
#[derive(Debug)]
pub enum Outcome {
    /// Nothing was changed.
    NotStarted(NotStarted),
    Finished {
        plan: Box<Plan>,
        report: Box<Report>,
        /// `None` if it was not kept after a successful run.
        log: Option<PathBuf>,
    },
}

struct Session<'a> {
    env: &'a Env,
    job: &'a JobRef,
    cancel: &'a Arc<AtomicBool>,
    front: &'a dyn Frontend,
}

/// Runs a job. `cancel` is reset for the commands at the end; whoever runs several jobs
/// needs another flag to skip the remaining ones.
pub fn run(
    env: &Env,
    job: &JobRef,
    opts: &PlanOptions,
    allow: Allow,
    cancel: &Arc<AtomicBool>,
    front: &dyn Frontend,
) -> Result<Outcome, AnyError> {
    let refuse = |why: NotStarted| {
        front.note(Note::NotStarted(&why));
        Ok(Outcome::NotStarted(why))
    };
    if !job.job.enabled {
        return refuse(vec![format!(
            "the job is disabled ({}); check it and set \"enabled\" to true",
            job.file.display()
        )]);
    }
    let lock = TargetLock::acquire(&env.paths.locks_dir(), &job.job.target)
        .map_err(|e| format!("locking the target: {e}"))?;
    let Some(_lock) = lock else {
        return refuse(vec!["another run is using this target".into()]);
    };
    let mut with_hooks = false;
    if !job.job.hooks.is_empty() {
        match front.confirm_hooks(&job.job.hooks)? {
            Ok(execute) => with_hooks = execute,
            Err(why) => return refuse(why),
        }
    }
    let session = Session {
        env,
        job,
        cancel,
        front,
    };
    let mut hooks = with_hooks.then(|| Commands {
        session: &session,
        context: HookContext::new(&job.id, &job.file, &job.job),
    });
    let mut log = None;
    let mut result = Ok(());
    if let Some(h) = &mut hooks {
        // Commands are only executed if that is recorded.
        match session.create_log() {
            Ok(l) => log = Some(l),
            Err(why) => return refuse(why),
        }
        result = h.pre(log.as_ref());
    }
    // An error must not prevent the commands at the end.
    let result = match result {
        Ok(()) => session.attempt(opts, allow, &mut log),
        Err(why) => Ok(Err(why)),
    };

    let (plan, mut report) = match result {
        Ok(Ok(r)) => r,
        Ok(Err(why)) => {
            front.note(Note::NotStarted(&why));
            let recorded = if why.is_empty() {
                vec!["declined or cancelled by the user".into()]
            } else {
                why
            };
            session.not_started(&recorded, hooks, log);
            return Ok(Outcome::NotStarted(recorded));
        }
        Err(e) => {
            session.not_started(&[with_causes(&*e)], hooks, log);
            return Err(e);
        }
    };
    if let Some(h) = &mut hooks {
        let failed = h.post(&report.status().to_string(), log.as_ref());
        report.warnings.extend(failed);
    }
    let log = session.finish(&plan, &mut report, log);
    Ok(Outcome::Finished {
        plan: Box::new(plan),
        report: Box::new(report),
        log,
    })
}

/// An error with everything that led to it.
pub fn with_causes(e: &(dyn std::error::Error + 'static)) -> String {
    let mut text = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        let more = c.to_string();
        // Some errors already contain their cause.
        if !text.ends_with(&more) {
            text = format!("{text}: {more}");
        }
        cause = c.source();
    }
    text
}

impl Session<'_> {
    fn not_started(&self, why: &[String], hooks: Option<Commands<'_>>, log: Option<RunLog>) {
        let with_hooks = hooks.is_some();
        if let Some(mut h) = hooks {
            h.post("not_started", log.as_ref());
        }
        if let Some(l) = log {
            if with_hooks {
                self.front.note(Note::Log(&l.finish_not_started(why)));
            } else {
                l.discard();
            }
        }
    }

    /// Scans, plans, asks and executes.
    fn attempt(
        &self,
        opts: &PlanOptions,
        mut allow: Allow,
        log: &mut Option<RunLog>,
    ) -> Result<Result<(Plan, Report), NotStarted>, AnyError> {
        let job = &self.job.job;
        let targets_dir = self.env.paths.targets_dir();
        let control = ScanControl {
            cancel: Arc::clone(self.cancel),
            ..ScanControl::default()
        };
        let plan = self.front.plan(control, &|control| {
            plan_job(&self.job.id, job, opts, control)
        });
        let mut plan = match plan {
            Err(
                PlanError::Source(ScanError::Cancelled) | PlanError::Target(ScanError::Cancelled),
            ) => return Ok(Err(Vec::new())),
            r => r?,
        };
        // Shown before.
        plan.warnings
            .retain(|w| !matches!(w, SafetyWarning::HooksNotExecuted { .. }));
        if let Err(why) = self.front.confirm(&mut plan, &mut allow)? {
            return Ok(Err(why));
        }
        // A run that nobody can look up later is not started.
        let log = match log {
            Some(l) => l,
            None => match self.create_log() {
                Ok(l) => log.insert(l),
                Err(why) => return Ok(Err(why)),
            },
        };
        if let Err(e) = log.plan(&plan) {
            return Ok(Err(vec![self.log_error(&e)]));
        }
        // From now on, no job may rely on what the target contained so far.
        if let Err(e) = saved::discard(&targets_dir, &job.target) {
            return Ok(Err(vec![format!(
                "the saved state of the target cannot be removed from {}: {e}",
                targets_dir.display()
            )]));
        }
        let control = RunControl {
            cancel: Arc::clone(self.cancel),
            attended: self.front.is_attended(),
            ..RunControl::default()
        };
        let log = &*log;
        let report = self.front.execute(&plan, control, &|control, show| {
            execute(&plan, job, &allow, control, &|e| {
                // First the log: showing it may block.
                let lost = log.event(&e);
                show(e);
                if let Err(e) = lost {
                    let text = format!("writing the log {}: {e}", log.path().display());
                    show(Event::Failed(&Problem::new(Path::new(""), text)));
                }
            })
        });
        match report {
            Ok(r) => {
                // Before the commands at the end, which may unmount the target.
                if job.behaviour.fast_mode
                    && let Some(file) = &opts.saved_target
                    && let Err(why) = saved::save(file, &plan, job, &r)
                {
                    let text = format!("the next run scans the target completely: {why}");
                    self.front.note(Note::Info(&text));
                    self.logged(log.event(&Event::Note(&text)));
                }
                Ok(Ok((plan, r)))
            }
            Err(RunError::Refused(problems)) => Ok(Err(problems)),
            Err(e) => Err(e.into()),
        }
    }

    /// Completes the log and adds the run to the history.
    fn finish(&self, plan: &Plan, report: &mut Report, log: Option<RunLog>) -> Option<PathBuf> {
        let settings = &self.env.settings.logs;
        let warn = |text: &str| self.front.note(Note::Warning(text));
        let keep = self.job.job.logs.keep_successful;
        let known = report.warnings.len();
        let log = log.and_then(|l| l.finish(report, keep.unwrap_or(settings.keep_successful)));
        for w in &report.warnings[known..] {
            warn(&w.to_string());
        }
        // First the history: nothing else may prevent it.
        let file = self.env.paths.history_file();
        let record = Record::new(&self.job.file, plan, report, log.clone());
        if let Err(e) = history::append(&file, &record) {
            let text = format!("writing {}: {e}", file.display());
            self.front.note(Note::Error(&text));
        }
        for dir in self.env.paths.all_logs_dirs(&self.env.settings) {
            match log::tidy(&dir, &self.job.file, settings.keep_days) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    warn(&format!("tidying up {}: {e}", dir.display()));
                }
                _ => {}
            }
        }
        log
    }

    fn create_log(&self) -> Result<RunLog, NotStarted> {
        let j = self.job;
        RunLog::create(&self.env.logs_dir, &j.file, &j.id, &j.job)
            .map_err(|e| vec![self.log_error(&e)])
    }

    fn log_error(&self, e: &io::Error) -> String {
        let dir = self.env.logs_dir.display();
        format!("the log cannot be written in {dir}: {e}")
    }

    fn logged(&self, r: io::Result<()>) {
        if let Err(e) = r {
            self.front
                .note(Note::Error(&format!("writing the log: {e}")));
        }
    }
}

/// Executes the commands of the job.
struct Commands<'a> {
    session: &'a Session<'a>,
    context: HookContext,
}

impl Commands<'_> {
    /// The first command that fails is the last one.
    fn pre(&self, log: Option<&RunLog>) -> Result<(), NotStarted> {
        for c in &self.session.job.job.hooks.pre {
            let r = self.run(HookPhase::Pre, c, log);
            if !r.is_ok() {
                return Err(vec![format!(
                    "the command {} failed: {}",
                    visible(c),
                    r.outcome
                )]);
            }
        }
        Ok(())
    }

    /// Executes all commands that are due with this status. Returns those that failed.
    fn post(&mut self, status: &str, log: Option<&RunLog>) -> Vec<Problem> {
        // The run was cancelled, not the cleaning up.
        self.session.cancel.store(false, Ordering::Relaxed);
        self.context.status = Some(status.to_owned());
        let commands = self.session.job.job.hooks.after(status);
        let failed = commands.filter_map(|c| {
            let r = self.run(HookPhase::Post, c, log);
            (!r.is_ok()).then(|| {
                let text = format!("the command {} failed: {}", visible(c), r.outcome);
                let p = Problem::new(Path::new(""), text);
                if let Some(l) = log {
                    self.session.logged(l.event(&Event::Warning(&p)));
                }
                p
            })
        });
        failed.collect()
    }

    fn run(&self, phase: HookPhase, command: &str, log: Option<&RunLog>) -> HookResult {
        let front = self.session.front;
        front.note(Note::Command(phase, command));
        let seconds = self.session.job.job.hooks.timeout_s;
        let r = run_hook(
            phase,
            command,
            &self.context,
            (seconds > 0).then(|| Duration::from_secs(seconds.into())),
            self.session.cancel,
            &mut |line| front.note(Note::Output(line)),
        );
        if !r.is_ok() {
            front.note(Note::CommandFailed(&r));
        }
        if let Some(l) = log {
            self.session.logged(l.hook(&r));
        }
        r
    }
}
