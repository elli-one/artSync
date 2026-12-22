//! `artsync run`: shows what will be done, asks, and does it.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::process::getpgrp;
use rustix::termios::tcgetpgrp;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use artsync_config::{Paths, Settings, load_settings};
use artsync_core::exec::{Event, Problem};
use artsync_core::format::human_bytes;
use artsync_core::history::{self, Record};
use artsync_core::hooks::{HookContext, HookPhase, HookResult, run_hook};
use artsync_core::lock::TargetLock;
use artsync_core::log::{self, RunLog};
use artsync_core::names::visible;
use artsync_core::plan::{PlanError, SafetyWarning};
use artsync_core::safety::blockers;
use artsync_core::saved;
use artsync_core::scan::{ScanControl, ScanError};
use artsync_core::{Allow, Plan, Report, RunControl, RunError, RunStatus, execute, plan_job};

use crate::plan::{
    FoundJob, GREEN, RED, YELLOW, find_jobs, paint, plan_options, print_item, print_paths,
    print_summary, printable, show, write_columns,
};

#[derive(clap::Args)]
pub struct RunArgs {
    /// Jobs as listed by `artsync jobs` (`group/job`), groups, or paths to job files (.json).
    /// Several jobs are executed one after the other.
    #[arg(required_unless_present = "all_jobs", value_name = "JOB")]
    jobs: Vec<String>,
    /// All jobs that are not disabled.
    #[arg(long, conflicts_with = "jobs")]
    all_jobs: bool,
    /// Job directory (default: ~/.config/artsync/jobs).
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Do not ask before the run (for scripts). Does not confirm more deletions than
    /// `safety.max_delete_percent` allows.
    #[arg(long)]
    yes: bool,
    /// Confirm up to N deletions, even if they exceed `safety.max_delete_percent`.
    #[arg(long, value_name = "N")]
    allow_deletions: Option<u64>,
    /// Delete surplus entries before copying, if there is not enough space otherwise. If
    /// copying fails afterwards, they are gone nevertheless.
    #[arg(long)]
    delete_first: bool,
    /// Create the target directory if it does not exist.
    #[arg(long)]
    create_target: bool,
    /// Accept that source or target are on another device than in the last run.
    #[arg(long)]
    allow_changed_device: bool,
    /// The source is below /mnt or /media (or a mount point from /etc/fstab), but really
    /// is on the system disk.
    #[arg(long)]
    allow_unmounted_source: bool,
    /// Execute the commands of the job (`hooks`) without asking; required with `--yes`.
    #[arg(long, conflicts_with = "no_hooks")]
    allow_hooks: bool,
    /// Do not execute the commands of the job.
    #[arg(long)]
    no_hooks: bool,
    /// Scan the target even if the job uses fast mode.
    #[arg(long)]
    full_scan: bool,
    /// Number of threads per scan (default: 1 for a hard disk, one per CPU for an SSD).
    #[arg(long)]
    threads: Option<usize>,
}

/// Deletions listed before asking.
const LISTED_DELETIONS: usize = 20;

/// Nothing was changed: refused by a safety rule or declined by the user.
const NOT_STARTED: u8 = 3;

const NO_TERMINAL: &str =
    "there is no terminal to ask for confirmation (--yes runs without asking)";

/// Why a run did not start. Empty if the user declined.
type NotStarted = Vec<String>;

/// Messages must not end the program if the terminal is gone: commands to clean up may
/// still have to be run.
macro_rules! note {
    ($($arg:tt)*) => {{ let _ = writeln!(io::stderr(), $($arg)*); }};
}

/// The same for all jobs.
struct Env {
    paths: Paths,
    settings: Settings,
    logs_dir: PathBuf,
    color: bool,
    /// Set by Ctrl+C and similar signals; reset for the commands at the end of a job.
    cancel: Arc<AtomicBool>,
    /// Set by the same signals and never reset: no other job is started.
    interrupted: Arc<AtomicBool>,
}

/// Everything about a job that is known before the plan.
struct Setup {
    found: FoundJob,
    logs_dir: PathBuf,
    /// Saved states for fast mode.
    targets_dir: PathBuf,
    color: bool,
    cancel: Arc<AtomicBool>,
}

/// How a job ended.
struct Ended {
    code: u8,
    text: String,
}

impl Ended {
    fn not_started(why: &[String]) -> Self {
        Self {
            code: NOT_STARTED,
            text: match why.first() {
                Some(w) => format!("not started: {w}"),
                None => "not started: declined or cancelled".into(),
            },
        }
    }
}

pub fn cmd_run(a: RunArgs) -> Result<ExitCode> {
    let mut selected = find_jobs(&a.jobs, a.all_jobs, a.dir.as_deref())?;
    let paths = Paths::from_env().context("HOME is not set")?;
    let settings = load_settings(&paths.settings_file())?;
    let logs_dir = paths.logs_dir(&settings);
    if !logs_dir.is_absolute() {
        bail!("logs.dir must be an absolute path: {}", logs_dir.display());
    }
    let jobs = std::mem::take(&mut selected.jobs);
    if selected.series {
        // They answer the question of a safety rule for a certain job, not for any.
        let given = [
            (a.allow_deletions.is_some(), "--allow-deletions"),
            (a.delete_first, "--delete-first"),
            (a.create_target, "--create-target"),
            (a.allow_changed_device, "--allow-changed-device"),
            (a.allow_unmounted_source, "--allow-unmounted-source"),
        ];
        if let Some((_, option)) = given.iter().find(|(set, _)| *set) {
            return refuse_all(&[format!("{option} is only possible for a single job")]);
        }
    }
    let (cancel, interrupted) = watch_signals()?;
    let env = Env {
        color: io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        paths,
        settings,
        logs_dir,
        cancel,
        interrupted,
    };
    if selected.series {
        let code = selected.report();
        return Ok(ExitCode::from(run_series(&a, &env, jobs, code)));
    }
    let mut code = 0;
    for found in jobs {
        code = run_job(&a, &env, found)?.code;
    }
    Ok(ExitCode::from(code))
}

/// Runs the jobs one after the other. A job that fails does not stop the others. Returns the
/// highest exit code.
fn run_series(a: &RunArgs, env: &Env, jobs: Vec<FoundJob>, mut code: u8) -> u8 {
    let count = jobs.len();
    let mut rows = Vec::new();
    for (i, found) in jobs.into_iter().enumerate() {
        let id = printable(&found.id);
        let ended = if env.interrupted.load(Ordering::Relaxed) {
            Ended::not_started(&[])
        } else {
            let title = format!("[{}/{count}] {id}", i + 1);
            let _ = writeln!(io::stdout(), "{}", paint(env.color, "1", &title));
            let r = run_job(a, env, found).unwrap_or_else(|e| {
                let text = printable(&format!("{e:#}"));
                note!("error: {text}");
                Ended {
                    code: 2,
                    text: format!("error: {text}"),
                }
            });
            let _ = writeln!(io::stdout());
            r
        };
        code = code.max(ended.code);
        let color = match ended.code {
            0 => GREEN,
            1 => YELLOW,
            _ => RED,
        };
        rows.push(([id, printable(&ended.text)], color));
    }
    if rows.is_empty() {
        note!("there is no job to run");
        return code.max(NOT_STARTED);
    }
    let cells: Vec<_> = rows.iter().map(|r| r.0.clone()).collect();
    let _ = write_columns(&mut io::stdout().lock(), &cells, |row, column, cell| {
        if column == 1 {
            paint(env.color, rows[row].1, cell)
        } else {
            cell.to_owned()
        }
    });
    code
}

fn run_job(a: &RunArgs, env: &Env, found: FoundJob) -> Result<Ended> {
    let (paths, settings) = (&env.paths, &env.settings);
    if !found.job.enabled {
        return refuse(&[format!(
            "the job is disabled ({}); check it and set \"enabled\" to true",
            found.file.display()
        )]);
    }
    let Some(_lock) =
        TargetLock::acquire(&paths.locks_dir(), &found.job.target).context("locking the target")?
    else {
        return refuse(&["another run is using this target".into()]);
    };
    let setup = Setup {
        color: env.color,
        targets_dir: paths.targets_dir(),
        cancel: Arc::clone(&env.cancel),
        found,
        logs_dir: env.logs_dir.clone(),
    };
    let job = &setup.found.job;

    let with_hooks = !job.hooks.is_empty() && !a.no_hooks;
    if !job.hooks.is_empty()
        && let Err(why) = hooks_confirmed(a, &setup)?
    {
        return refuse(&why);
    }
    let mut hooks = with_hooks.then(|| Hooks::new(&setup));
    let mut log = None;
    let mut result = Ok(());
    if let Some(h) = &mut hooks {
        // Commands are only executed if that is recorded.
        match create_log(&setup) {
            Ok(l) => log = Some(l),
            Err(why) => return refuse(&why),
        }
        result = h.pre(log.as_ref());
    }
    // An error must not prevent the commands at the end.
    let result = match result {
        Ok(()) => attempt(a, &setup, &mut log),
        Err(why) => Ok(Err(why)),
    };

    let (plan, mut report) = match result {
        Ok(Ok(r)) => r,
        r => {
            let why = match &r {
                Ok(Err(why)) if why.is_empty() => vec!["declined or cancelled by the user".into()],
                Ok(Err(why)) => why.clone(),
                Err(e) => vec![format!("{e:#}")],
                Ok(Ok(_)) => unreachable!("handled above"),
            };
            if let Ok(Err(why)) = &r {
                print_problems(why);
            }
            if let Some(h) = &mut hooks {
                h.post("not_started", log.as_ref());
            }
            if let Some(l) = log {
                if with_hooks {
                    note!("  log  {}", show(&l.finish_not_started(&why)));
                } else {
                    l.discard();
                }
            }
            return r.map(|_| Ended::not_started(&why));
        }
    };
    if let Some(h) = &mut hooks {
        let failed = h.post(&report.status().to_string(), log.as_ref());
        report.warnings.extend(failed);
    }

    let keep = job
        .logs
        .keep_successful
        .unwrap_or(settings.logs.keep_successful);
    let known = report.warnings.len();
    let log = log.and_then(|l| l.finish(&mut report, keep));
    for w in &report.warnings[known..] {
        note!("warning: {}", printable(&w.to_string()));
    }
    let file = &setup.found.file;
    if let Err(e) = log::tidy(&setup.logs_dir, file, settings.logs.keep_days) {
        note!("warning: tidying up {}: {e}", setup.logs_dir.display());
    }
    if settings.logs.dir.is_none() {
        link_logs(paths, &setup.logs_dir);
    }
    // First the history: it must not be missing because the terminal was closed.
    let recorded = history::append(
        &paths.history_file(),
        &Record::new(file, &plan, &report, log.clone()),
    );
    let _ = print_report(&report, setup.color);
    let _ = match &log {
        Some(p) => writeln!(io::stdout(), "  log  {}", show(p)),
        None => writeln!(
            io::stdout(),
            "  log  not kept after a successful run (logs.keep_successful)"
        ),
    };
    if let Err(e) = recorded {
        note!("error: writing {}: {e}", paths.history_file().display());
    }
    let status = report.status();
    Ok(Ended {
        code: match status {
            RunStatus::Success => 0,
            RunStatus::Warnings => 1,
            RunStatus::Failed => 2,
            RunStatus::Aborted => 3,
        },
        text: status.to_string(),
    })
}

/// Scans, plans, asks and executes.
fn attempt(
    a: &RunArgs,
    setup: &Setup,
    log: &mut Option<RunLog>,
) -> Result<std::result::Result<(Plan, Report), NotStarted>> {
    let found = &setup.found;
    let opts = plan_options(found, a.threads, a.delete_first, a.full_scan);
    let control = ScanControl {
        cancel: Arc::clone(&setup.cancel),
        ..ScanControl::default()
    };
    let plan = crate::with_control(true, control, |control| {
        plan_job(&found.id, &found.job, &opts, control)
    });
    let mut plan = match plan {
        Err(PlanError::Source(ScanError::Cancelled) | PlanError::Target(ScanError::Cancelled)) => {
            return Ok(Err(Vec::new()));
        }
        r => r?,
    };
    // Shown before.
    plan.warnings
        .retain(|w| !matches!(w, SafetyWarning::HooksNotExecuted { .. }));
    print_plan(&plan, setup.color).context("writing the plan")?;

    let mut allow = Allow {
        create_target: a.create_target,
        deletions: a.allow_deletions,
        changed_device: a.allow_changed_device,
        unmounted_source: a.allow_unmounted_source,
    };
    if let Err(why) = confirmed(&plan, &mut allow, a.yes, &setup.cancel)? {
        return Ok(Err(why));
    }

    // With `--yes`, nobody may be watching: such a run never waits for an answer.
    let attended = !a.yes && io::stdin().is_terminal() && io::stderr().is_terminal();
    // A run that nobody can look up later is not started.
    let log = match log {
        Some(l) => l,
        None => match create_log(setup) {
            Ok(l) => log.insert(l),
            Err(why) => return Ok(Err(why)),
        },
    };
    if let Err(e) = log.plan(&plan) {
        return Ok(Err(vec![log_error(setup, &e)]));
    }
    // From now on, no job may rely on what the target contained so far.
    if let Err(e) = saved::discard(&setup.targets_dir, &found.job.target) {
        return Ok(Err(vec![format!(
            "the saved state of the target cannot be removed from {}: {e}",
            setup.targets_dir.display()
        )]));
    }
    match execute_with_progress(setup, &plan, &allow, log, attended) {
        Ok(r) => {
            // Before the commands at the end, which may unmount the target.
            if found.job.behaviour.fast_mode
                && let Some(file) = &opts.saved_target
                && let Err(why) = saved::save(file, &plan, &found.job, &r)
            {
                let text = format!("the next run scans the target completely: {why}");
                note!("note: {}", printable(&text));
                if let Err(e) = log.event(&Event::Note(&text)) {
                    note!("error: writing the log: {e}");
                }
            }
            Ok(Ok((plan, r)))
        }
        Err(RunError::Refused(problems)) => Ok(Err(problems)),
        Err(e) => Err(e.into()),
    }
}

fn create_log(setup: &Setup) -> std::result::Result<RunLog, NotStarted> {
    let f = &setup.found;
    RunLog::create(&setup.logs_dir, &f.file, &f.id, &f.job).map_err(|e| vec![log_error(setup, &e)])
}

fn log_error(setup: &Setup, e: &io::Error) -> String {
    format!(
        "the log cannot be written in {}: {e}",
        setup.logs_dir.display()
    )
}

fn watch_signals() -> Result<(Arc<AtomicBool>, Arc<AtomicBool>)> {
    let cancel = Arc::new(AtomicBool::new(false));
    let interrupted = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        // The second signal ends the program at once, in case the device does not respond.
        signal_hook::flag::register_conditional_shutdown(signal, 130, Arc::clone(&cancel))
            .and_then(|_| signal_hook::flag::register(signal, Arc::clone(&cancel)))
            .and_then(|_| signal_hook::flag::register(signal, Arc::clone(&interrupted)))
            .context("setting up signal handling")?;
    }
    Ok((cancel, interrupted))
}

/// Shows the commands of the job and asks whether to execute them. They may come from an
/// imported job, so nobody may ever have seen them.
fn hooks_confirmed(a: &RunArgs, setup: &Setup) -> Result<std::result::Result<(), NotStarted>> {
    let hooks = &setup.found.job.hooks;
    println!("This job contains commands:");
    for (label, commands) in hooks.all() {
        for c in commands {
            println!("  {label:<15}  {}", visible(c));
        }
    }
    if a.no_hooks {
        println!("They are not executed (--no-hooks).\n");
        return Ok(Ok(()));
    }
    if !a.yes && !io::stdin().is_terminal() {
        return Ok(Err(vec![NO_TERMINAL.into()]));
    }
    if a.allow_hooks {
        println!();
        return Ok(Ok(()));
    }
    if a.yes {
        return Ok(Err(vec![
            "the commands of the job need --allow-hooks in addition to --yes \
             (--no-hooks runs the job without them)"
                .into(),
        ]));
    }
    let answer = prompt("Execute these commands? [y/N] ", &setup.cancel)?;
    println!();
    Ok(if is_yes(&answer) {
        Ok(())
    } else {
        Err(vec![
            "the commands were declined (--no-hooks runs the job without them)".into(),
        ])
    })
}

/// Executes the commands of the job.
struct Hooks<'a> {
    setup: &'a Setup,
    context: HookContext,
}

impl<'a> Hooks<'a> {
    fn new(setup: &'a Setup) -> Self {
        let f = &setup.found;
        Self {
            setup,
            context: HookContext::new(&f.id, &f.file, &f.job),
        }
    }

    /// The first command that fails is the last one.
    fn pre(&self, log: Option<&RunLog>) -> std::result::Result<(), NotStarted> {
        for c in &self.setup.found.job.hooks.pre {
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
        self.setup.cancel.store(false, Ordering::Relaxed);
        self.context.status = Some(status.to_owned());
        let commands = self.setup.found.job.hooks.after(status);
        let failed = commands.filter_map(|c| {
            let r = self.run(HookPhase::Post, c, log);
            (!r.is_ok()).then(|| {
                let text = format!("the command {} failed: {}", visible(c), r.outcome);
                let p = Problem::new(Path::new(""), text);
                if let Some(Err(e)) = log.map(|l| l.event(&Event::Warning(&p))) {
                    note!("error: writing the log: {e}");
                }
                p
            })
        });
        failed.collect()
    }

    fn run(&self, phase: HookPhase, command: &str, log: Option<&RunLog>) -> HookResult {
        note!("{}: {}", phase.name(), visible(command));
        let seconds = self.setup.found.job.hooks.timeout_s;
        let r = run_hook(
            phase,
            command,
            &self.context,
            (seconds > 0).then(|| Duration::from_secs(seconds.into())),
            &self.setup.cancel,
            &mut |line| note!("  | {line}"),
        );
        if !r.is_ok() {
            note!("  failed: {}", r.outcome);
        }
        if let Some(Err(e)) = log.map(|l| l.hook(&r)) {
            note!("error: writing the log: {e}");
        }
        r
    }
}

/// Makes the logs easy to find: `~/artsync/logs` (spec 08, no. 19). Whatever is already
/// there stays.
fn link_logs(paths: &Paths, logs_dir: &Path) {
    let Some(home) = &paths.home else { return };
    let link = home.join("artsync/logs");
    if link.symlink_metadata().is_ok() {
        return;
    }
    let made = std::fs::create_dir_all(home.join("artsync"))
        .and_then(|()| std::os::unix::fs::symlink(logs_dir, &link));
    if let Err(e) = made {
        eprintln!("warning: creating the link {}: {e}", link.display());
    }
}

fn refuse(problems: &[String]) -> Result<Ended> {
    print_problems(problems);
    Ok(Ended::not_started(problems))
}

fn refuse_all(problems: &[String]) -> Result<ExitCode> {
    print_problems(problems);
    Ok(ExitCode::from(NOT_STARTED))
}

fn print_problems(problems: &[String]) {
    if problems.is_empty() {
        note!("Not started, nothing was changed.");
        return;
    }
    note!("Not started, nothing was changed:");
    for p in problems {
        note!("  - {}", printable(p));
    }
}

fn print_plan(plan: &Plan, color: bool) -> io::Result<()> {
    let out = &mut io::BufWriter::new(io::stdout().lock());
    writeln!(out, "{}", printable(&plan.job_name))?;
    print_paths(out, plan)?;
    let deletions: Vec<_> = plan
        .items
        .iter()
        .filter(|i| i.is_surplus_deletion() || i.makes_way_for.is_some())
        .collect();
    for item in deletions.iter().take(LISTED_DELETIONS) {
        print_item(out, plan, item, color)?;
    }
    if deletions.len() > LISTED_DELETIONS {
        writeln!(
            out,
            "… {} more deletions, see `artsync plan`",
            deletions.len() - LISTED_DELETIONS
        )?;
    }
    if !deletions.is_empty() {
        writeln!(out)?;
    }
    print_summary(out, plan, color)?;
    for e in &plan.errors {
        writeln!(out, "{} {}", paint(color, RED, "error:"), printable(e))?;
    }
    writeln!(out)?;
    out.flush()
}

/// Checks the safety rules and asks the user.
fn confirmed(
    plan: &Plan,
    allow: &mut Allow,
    yes: bool,
    cancel: &AtomicBool,
) -> Result<std::result::Result<(), NotStarted>> {
    let ask = !yes && io::stdin().is_terminal();
    let deletions = plan.summary.deletions();
    let too_many = ask
        && !plan.deletions_postponed()
        && allow.deletions.is_none_or(|a| a < deletions)
        && plan
            .warnings
            .iter()
            .any(|w| matches!(w, SafetyWarning::ManyDeletions { .. }));
    // What the user is going to be asked is not a reason to refuse yet.
    let assumed = Allow {
        deletions: if too_many {
            Some(deletions)
        } else {
            allow.deletions
        },
        ..allow.clone()
    };
    let problems = blockers(plan, &assumed);
    if !problems.is_empty() {
        return Ok(Err(problems));
    }
    if !plan.summary.has_changes() || yes {
        return Ok(Ok(()));
    }
    if !ask {
        return Ok(Err(vec![NO_TERMINAL.into()]));
    }

    let target = show(&plan.target);
    let ok = if too_many {
        let text = format!(
            "This run DELETES {deletions} entries in {target}.\n\
             Type {deletions} to confirm, anything else cancels: "
        );
        prompt(&text, cancel)? == deletions.to_string()
    } else {
        let overwritten = plan.items.iter().filter(|i| i.overwrites()).count();
        let effect = match (deletions, overwritten) {
            _ if plan.deletions_postponed() => "deletes nothing".to_owned(),
            (0, 0) => "deletes and overwrites nothing".to_owned(),
            (d, o) => format!("deletes {d} and overwrites {o} entries"),
        };
        let text = format!("This run {effect} in {target}. Start? [y/N] ");
        is_yes(&prompt(&text, cancel)?)
    };
    if !ok {
        return Ok(Err(Vec::new()));
    }
    *allow = assumed;
    Ok(Ok(()))
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.to_lowercase().as_str(), "y" | "yes")
}

/// Asks in the terminal. The answer is empty if the user cancels.
fn prompt(text: &str, cancel: &AtomicBool) -> Result<String> {
    // No macros that panic: the terminal may be gone.
    let mut out = io::stdout();
    write!(out, "{text}")?;
    out.flush()?;
    let stdin = io::stdin();
    while !has_input(&stdin)? {
        if cancel.load(Ordering::Relaxed) {
            let _ = writeln!(out);
            return Ok(String::new());
        }
    }
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Waits a moment for a line.
fn has_input(stdin: &io::Stdin) -> io::Result<bool> {
    let mut fds = [PollFd::new(stdin, PollFlags::IN)];
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 200_000_000,
    };
    match poll(&mut fds, Some(&timeout)) {
        Ok(n) => Ok(n > 0),
        Err(Errno::INTR) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn execute_with_progress(
    setup: &Setup,
    plan: &Plan,
    allow: &Allow,
    log: &RunLog,
    attended: bool,
) -> std::result::Result<Report, RunError> {
    let control = RunControl {
        cancel: Arc::clone(&setup.cancel),
        attended,
        ..RunControl::default()
    };

    let live = io::stderr().is_terminal();
    let done = AtomicBool::new(false);
    // The progress line and the messages must not mix.
    let screen = Mutex::new(io::stderr());
    let clear = if live { "\r\x1b[K" } else { "" };
    let on_event = |e: Event<'_>| {
        // First the log: the terminal may block.
        let lost = log.event(&e).err().map(|e| {
            let text = format!("writing the log {}: {e}", log.path().display());
            Problem::new(Path::new(""), text)
        });
        if let Event::Paused(why) = e {
            let mut s = screen.lock().expect("no panic while holding the lock");
            let _ = writeln!(
                s,
                "{clear}{} {why}\n  Enter continues, Ctrl+C ends the run",
                paint(live, YELLOW, "PAUSED:"),
            );
        }
        if let Event::Note(text) = e {
            let mut s = screen.lock().expect("no panic while holding the lock");
            let _ = writeln!(s, "{clear}{} {text}", paint(live, YELLOW, "note:"));
        }
        let shown = match e {
            Event::Failed(p) => Some(("error:", RED, p)),
            Event::Warning(p) => Some(("warning:", YELLOW, p)),
            _ => None,
        };
        let lost = lost.iter().map(|p| ("error:", RED, p));
        for (label, code, p) in lost.chain(shown) {
            let mut s = screen.lock().expect("no panic while holding the lock");
            let _ = writeln!(
                s,
                "{clear}{} {}",
                paint(live, code, label),
                printable(&p.to_string())
            );
        }
    };
    let progress = || {
        let started = Instant::now();
        while !done.load(Ordering::Relaxed) {
            std::thread::park_timeout(Duration::from_millis(500));
            let line = progress_line(plan, &control, started.elapsed());
            let mut s = screen.lock().expect("no panic while holding the lock");
            let _ = write!(s, "{clear}{line}");
            let _ = s.flush();
        }
        let _ = write!(
            screen.lock().expect("no panic while holding the lock"),
            "{clear}"
        );
    };
    std::thread::scope(|s| {
        let ticker = live.then(|| s.spawn(progress));
        if attended {
            eprintln!("  p + Enter pauses, Ctrl+C ends the run");
            s.spawn(|| read_keys(&control, &done));
        }
        let result = execute(plan, &setup.found.job, allow, &control, &on_event);
        done.store(true, Ordering::Relaxed);
        if let Some(t) = ticker {
            t.thread().unpark();
        }
        result
    })
}

/// `p` and Enter pause the run; when it is paused, Enter continues.
fn read_keys(control: &RunControl, done: &AtomicBool) {
    let stdin = io::stdin();
    while !done.load(Ordering::Relaxed) {
        match has_input(&stdin) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        // In the background, reading would stop the whole process.
        if tcgetpgrp(&stdin) != Ok(getpgrp()) {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        // The terminal hands over one line at a time.
        let mut buffer = [0; 256];
        let line = match rustix::io::read(&stdin, &mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(n) => String::from_utf8_lossy(&buffer[..n]),
        };
        if control.pause.load(Ordering::Relaxed) {
            control.pause.store(false, Ordering::Relaxed);
        } else if line.trim().eq_ignore_ascii_case("p") {
            control.pause.store(true, Ordering::Relaxed);
        }
    }
}

fn progress_line(plan: &Plan, control: &RunControl, elapsed: Duration) -> String {
    let s = &plan.summary;
    let total = s.copy_new.bytes + s.overwrite.bytes;
    let bytes = control.bytes_done.load(Ordering::Relaxed);
    let items = control.items_done.load(Ordering::Relaxed);
    let count = plan.items.len() as u64 - s.skip.count - s.conflict.count;
    if control.cancel.load(Ordering::Relaxed) {
        return "  stopping …".into();
    }
    if control.pause.load(Ordering::Relaxed) {
        return "  paused".into();
    }
    if control.target_busy.load(Ordering::Relaxed) {
        return format!("  {items}/{count}  target busy, waiting …");
    }
    if items >= count {
        return "  waiting until everything is written to the device …".into();
    }
    let rate = bytes as f64 / elapsed.as_secs_f64().max(0.1);
    let mut line = format!(
        "  {items}/{count}  {} of {}  {}/s",
        human_bytes(bytes),
        human_bytes(total),
        human_bytes(rate as u64)
    );
    if bytes < total && rate >= 1.0 {
        let left = Duration::from_secs_f64((total - bytes) as f64 / rate);
        line.push_str(&format!("  {} left", human_duration(left)));
    }
    let current = control
        .current
        .lock()
        .expect("no panic while holding the lock");
    let name = current.file_name().unwrap_or_default().to_string_lossy();
    // Longer lines would wrap and could not be cleared.
    let name: String = printable(&name).chars().take(24).collect();
    format!("{line}  {name}")
}

fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn print_report(r: &Report, color: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let status = r.status();
    let code = match status {
        RunStatus::Success => GREEN,
        RunStatus::Warnings => YELLOW,
        RunStatus::Failed | RunStatus::Aborted => RED,
    };
    let reason = match &r.aborted {
        Some(a) => format!(": {a}"),
        None => String::new(),
    };
    writeln!(
        out,
        "{}{reason}",
        paint(color, code, &status.to_string().to_uppercase())
    )?;
    let d = &r.done;
    let bytes = d.copy_new.bytes + d.overwrite.bytes;
    writeln!(
        out,
        "  {} copied, {} overwritten ({}), {} deleted, {} renamed, {} directories created",
        d.copy_new.count,
        d.overwrite.count,
        human_bytes(bytes),
        d.deletions(),
        d.rename_case.count,
        d.create_dir.count,
    )?;
    if d.hard_link.count > 0 {
        writeln!(out, "  {} hard links created", d.hard_link.count)?;
    }
    if d.update_meta.count + d.set_dir_times.count > 0 {
        writeln!(
            out,
            "  {} metadata updated, {} directory times set",
            d.update_meta.count, d.set_dir_times.count
        )?;
    }
    let secs = (r.duration - r.paused).as_secs_f64();
    writeln!(
        out,
        "  time {secs:.1} s, {}/s including the wait for the device",
        human_bytes((bytes as f64 / secs.max(0.001)) as u64)
    )?;
    if !r.waited.is_zero() {
        writeln!(
            out,
            "  waited {:.0} s of it for the target, which was busy",
            r.waited.as_secs_f64()
        )?;
    }
    if !r.paused.is_zero() {
        writeln!(out, "  paused {:.1} s in addition", r.paused.as_secs_f64())?;
    }
    if !r.failures.is_empty() || !r.warnings.is_empty() || r.conflicts > 0 {
        writeln!(
            out,
            "  {} errors, {} conflicts, {} warnings",
            r.failures.len(),
            r.conflicts,
            r.warnings.len()
        )?;
    }
    if r.deletions_postponed > 0 {
        writeln!(
            out,
            "  {} entries were NOT deleted, because not everything could be copied",
            r.deletions_postponed
        )?;
    }
    if r.owner_skipped {
        writeln!(
            out,
            "  the owner of some entries could not be kept (needs root)"
        )?;
    }
    if r.aborted.is_some() {
        writeln!(
            out,
            "  the target is consistent; the next run does what is left"
        )?;
    }
    Ok(())
}
