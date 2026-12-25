//! `artsync run`: shows what will be done, asks, and does it.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::process::getpgrp;
use rustix::termios::tcgetpgrp;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use artsync_config::{Hooks, Paths, load_settings};
use artsync_core::exec::Event;
use artsync_core::format::human_bytes;
use artsync_core::names::visible;
use artsync_core::plan::{PlanError, PlanOptions, SafetyWarning};
use artsync_core::safety::blockers;
use artsync_core::scan::ScanControl;
use artsync_core::session::{
    self, AnyError, Env, ExecuteFn, Frontend, NotStarted, Note, Outcome, ScanFn,
};
use artsync_core::{Allow, Plan, Report, RunControl, RunError, RunStatus};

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
    /// Compare the contents of all files, not only size and time. Reads both sides
    /// completely, so it also finds damaged files.
    #[arg(long)]
    contents: bool,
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

/// Messages must not end the program if the terminal is gone: commands to clean up may
/// still have to be run.
macro_rules! note {
    ($($arg:tt)*) => {{ let _ = writeln!(io::stderr(), $($arg)*); }};
}

/// The same for all jobs.
struct Context {
    env: Env,
    color: bool,
    /// Set by Ctrl+C and similar signals; reset for the commands at the end of a job.
    cancel: Arc<AtomicBool>,
    /// Set by the same signals and never reset: no other job is started.
    interrupted: Arc<AtomicBool>,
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

pub fn cmd_run(a: RunArgs) -> anyhow::Result<ExitCode> {
    let mut selected = find_jobs(&a.jobs, a.all_jobs, a.dir.as_deref())?;
    let paths = Paths::from_env().context("HOME is not set")?;
    let settings = load_settings(&paths.settings_file())?;
    let env = Env::new(paths, settings).map_err(anyhow::Error::msg)?;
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
    let context = Context {
        env,
        color: io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        cancel,
        interrupted,
    };
    if selected.series {
        let code = selected.report();
        return Ok(ExitCode::from(run_series(&a, &context, jobs, code)));
    }
    let mut code = 0;
    for found in jobs {
        code = run_job(&a, &context, &found)?.code;
    }
    Ok(ExitCode::from(code))
}

/// Runs the jobs one after the other. A job that fails does not stop the others. Returns the
/// highest exit code.
fn run_series(a: &RunArgs, env: &Context, jobs: Vec<FoundJob>, mut code: u8) -> u8 {
    let count = jobs.len();
    let mut rows = Vec::new();
    for (i, found) in jobs.into_iter().enumerate() {
        let id = printable(&found.id);
        let ended = if env.interrupted.load(Ordering::Relaxed) {
            Ended::not_started(&[])
        } else {
            let title = format!("[{}/{count}] {id}", i + 1);
            let _ = writeln!(io::stdout(), "{}", paint(env.color, "1", &title));
            let r = run_job(a, env, &found).unwrap_or_else(|e| {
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

fn run_job(a: &RunArgs, c: &Context, found: &FoundJob) -> anyhow::Result<Ended> {
    let opts = PlanOptions {
        full_scan: a.full_scan,
        contents: a.contents,
        ..plan_options(found, a.threads, a.delete_first)
    };
    let allow = Allow {
        create_target: a.create_target,
        deletions: a.allow_deletions,
        changed_device: a.allow_changed_device,
        unmounted_source: a.allow_unmounted_source,
    };
    let terminal = Terminal {
        a,
        color: c.color,
        cancel: &c.cancel,
    };
    let outcome = session::run(&c.env, found, &opts, allow, &c.cancel, &terminal)
        .map_err(anyhow::Error::from_boxed)?;
    let (report, log) = match outcome {
        Outcome::NotStarted(why) => return Ok(Ended::not_started(&why)),
        Outcome::Finished { report, log, .. } => (report, log),
    };
    let _ = print_report(&report, c.color);
    let _ = match &log {
        Some(p) => writeln!(io::stdout(), "  log  {}", show(p)),
        None => writeln!(
            io::stdout(),
            "  log  not kept after a successful run (logs.keep_successful)"
        ),
    };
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

struct Terminal<'a> {
    a: &'a RunArgs,
    color: bool,
    cancel: &'a AtomicBool,
}

impl Frontend for Terminal<'_> {
    fn note(&self, n: Note<'_>) {
        match n {
            Note::Command(phase, c) => note!("{}: {}", phase.name(), visible(c)),
            Note::Output(line) => note!("  | {line}"),
            Note::CommandFailed(r) => note!("  failed: {}", r.outcome),
            Note::NotStarted(why) => print_problems(why),
            Note::Log(p) => note!("  log  {}", show(p)),
            Note::Info(text) => note!("note: {}", printable(text)),
            Note::Warning(text) => note!("warning: {}", printable(text)),
            Note::Error(text) => note!("error: {}", printable(text)),
        }
    }

    fn confirm_hooks(&self, hooks: &Hooks) -> Result<Result<bool, NotStarted>, AnyError> {
        Ok(hooks_confirmed(self.a, hooks, self.cancel)?)
    }

    fn plan(&self, control: ScanControl, scan: ScanFn<'_>) -> Result<Plan, PlanError> {
        crate::with_control(true, control, scan)
    }

    fn confirm(
        &self,
        plan: &mut Plan,
        allow: &mut Allow,
    ) -> Result<Result<(), NotStarted>, AnyError> {
        print_plan(plan, self.color).context("writing the plan")?;
        Ok(confirmed(plan, allow, self.a.yes, self.cancel)?)
    }

    /// With `--yes`, nobody may be watching: such a run never waits for an answer.
    fn is_attended(&self) -> bool {
        !self.a.yes && io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    fn execute(
        &self,
        plan: &Plan,
        control: RunControl,
        run: ExecuteFn<'_>,
    ) -> Result<Report, RunError> {
        execute_with_progress(plan, &control, run)
    }
}

fn watch_signals() -> anyhow::Result<(Arc<AtomicBool>, Arc<AtomicBool>)> {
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
fn hooks_confirmed(
    a: &RunArgs,
    hooks: &Hooks,
    cancel: &AtomicBool,
) -> anyhow::Result<Result<bool, NotStarted>> {
    println!("This job contains commands:");
    for (label, commands) in hooks.all() {
        for c in commands {
            println!("  {label:<15}  {}", visible(c));
        }
    }
    if a.no_hooks {
        println!("They are not executed (--no-hooks).\n");
        return Ok(Ok(false));
    }
    if !a.yes && !io::stdin().is_terminal() {
        return Ok(Err(vec![NO_TERMINAL.into()]));
    }
    if a.allow_hooks {
        println!();
        return Ok(Ok(true));
    }
    if a.yes {
        return Ok(Err(vec![
            "the commands of the job need --allow-hooks in addition to --yes \
             (--no-hooks runs the job without them)"
                .into(),
        ]));
    }
    let answer = prompt("Execute these commands? [y/N] ", cancel)?;
    println!();
    Ok(if is_yes(&answer) {
        Ok(true)
    } else {
        Err(vec![
            "the commands were declined (--no-hooks runs the job without them)".into(),
        ])
    })
}

fn refuse_all(problems: &[String]) -> anyhow::Result<ExitCode> {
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
) -> anyhow::Result<Result<(), NotStarted>> {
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
fn prompt(text: &str, cancel: &AtomicBool) -> anyhow::Result<String> {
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
    plan: &Plan,
    control: &RunControl,
    run: ExecuteFn<'_>,
) -> Result<Report, RunError> {
    let live = io::stderr().is_terminal();
    let done = AtomicBool::new(false);
    // The progress line and the messages must not mix.
    let screen = Mutex::new(io::stderr());
    let clear = if live { "\r\x1b[K" } else { "" };
    let on_event = |e: Event<'_>| {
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
        if let Some((label, code, p)) = shown {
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
            let line = progress_line(plan, control, started.elapsed());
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
        if control.attended {
            eprintln!("  p + Enter pauses, Ctrl+C ends the run");
            s.spawn(|| read_keys(control, &done));
        }
        let result = run(control, &on_event);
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
    if control.syncing.load(Ordering::Relaxed) {
        return "  waiting until everything is written to the device …".into();
    }
    if control.cancel.load(Ordering::Relaxed) {
        return "  stopping …".into();
    }
    if control.pause.load(Ordering::Relaxed) {
        return "  paused".into();
    }
    if control.target_busy.load(Ordering::Relaxed) {
        return format!("  {items}/{count}  target busy, waiting …");
    }
    if control.verifying.load(Ordering::Relaxed) {
        return format!("  {items}/{count}  comparing the copy with the source …");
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
    if r.verified > 0 {
        writeln!(out, "  {} copies verified", r.verified)?;
    }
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
