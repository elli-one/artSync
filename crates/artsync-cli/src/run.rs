//! `artsync run`: shows what will be done, asks, and does it.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use artsync_config::{Paths, load_settings};
use artsync_core::exec::{Event, Problem};
use artsync_core::format::human_bytes;
use artsync_core::history::{self, Record};
use artsync_core::lock::TargetLock;
use artsync_core::log::{self, RunLog};
use artsync_core::plan::SafetyWarning;
use artsync_core::safety::blockers;
use artsync_core::{Allow, Plan, Report, RunControl, RunError, RunStatus, execute, plan_job};

use crate::plan::{
    FoundJob, GREEN, RED, YELLOW, find_job, paint, plan_options, print_item, print_paths,
    print_summary, printable, show,
};

#[derive(clap::Args)]
pub struct RunArgs {
    /// Job as listed by `artsync jobs` (`group/job`), or path to a job file (.json).
    job: String,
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
    /// Number of threads per scan (default: 1 for a hard disk, one per CPU for an SSD).
    #[arg(long)]
    threads: Option<usize>,
}

/// Deletions listed before asking.
const LISTED_DELETIONS: usize = 20;

/// Nothing was changed: refused by a safety rule or declined by the user.
const NOT_STARTED: u8 = 3;

pub fn cmd_run(a: RunArgs) -> Result<ExitCode> {
    let found = find_job(&a.job, a.dir.as_deref())?;
    if !found.job.enabled {
        return refuse(&[format!(
            "the job is disabled ({}); check it and set \"enabled\" to true",
            found.file.display()
        )]);
    }
    let paths = Paths::from_env().context("HOME is not set")?;
    let settings = load_settings(&paths.settings_file())?;
    let logs_dir = paths.logs_dir(&settings);
    if !logs_dir.is_absolute() {
        bail!("logs.dir must be an absolute path: {}", logs_dir.display());
    }
    let Some(_lock) =
        TargetLock::acquire(&paths.locks_dir(), &found.job.target).context("locking the target")?
    else {
        return refuse(&["another run is using this target".into()]);
    };

    let opts = plan_options(&found, a.threads, a.delete_first);
    let plan = crate::with_progress(true, |control| {
        plan_job(&found.id, &found.job, &opts, control)
    })?;
    let color =
        io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    print_plan(&plan, color).context("writing the plan")?;

    let mut allow = Allow {
        create_target: a.create_target,
        deletions: a.allow_deletions,
        changed_device: a.allow_changed_device,
        unmounted_source: a.allow_unmounted_source,
    };
    if !confirmed(&plan, &mut allow, a.yes)? {
        return Ok(ExitCode::from(NOT_STARTED));
    }

    // A run that nobody can look up later is not started.
    let log = match RunLog::create(&logs_dir, &found.file, &plan) {
        Ok(l) => l,
        Err(e) => {
            return refuse(&[format!(
                "the log cannot be written in {}: {e}",
                logs_dir.display()
            )]);
        }
    };
    let mut report = match execute_with_progress(&found, &plan, &allow, &log) {
        Ok(Ok(r)) => r,
        r => {
            log.discard();
            return match r? {
                Err(RunError::Refused(problems)) => refuse(&problems),
                Err(e) => Err(e.into()),
                Ok(_) => unreachable!("handled above"),
            };
        }
    };
    let keep = found
        .job
        .logs
        .keep_successful
        .unwrap_or(settings.logs.keep_successful);
    let known = report.warnings.len();
    let log = log.finish(&mut report, keep);
    for w in &report.warnings[known..] {
        eprintln!("warning: {}", printable(&w.to_string()));
    }
    if let Err(e) = log::tidy(&logs_dir, &found.file, settings.logs.keep_days) {
        eprintln!("warning: tidying up {}: {e}", logs_dir.display());
    }
    if settings.logs.dir.is_none() {
        link_logs(&paths, &logs_dir);
    }
    // First the history: it must not be missing because the terminal was closed.
    let recorded = history::append(
        &paths.history_file(),
        &Record::new(&found.file, &plan, &report, log.clone()),
    );
    let _ = print_report(&report, color);
    match &log {
        Some(p) => println!("  log  {}", show(p)),
        None => println!("  log  not kept after a successful run (logs.keep_successful)"),
    }
    if let Err(e) = recorded {
        eprintln!("error: writing {}: {e}", paths.history_file().display());
    }
    Ok(ExitCode::from(match report.status() {
        RunStatus::Success => 0,
        RunStatus::Warnings => 1,
        RunStatus::Failed => 2,
        RunStatus::Aborted => 3,
    }))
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

fn refuse(problems: &[String]) -> Result<ExitCode> {
    print_problems(problems);
    Ok(ExitCode::from(NOT_STARTED))
}

fn print_problems(problems: &[String]) {
    eprintln!("Not started, nothing was changed:");
    for p in problems {
        eprintln!("  - {}", printable(p));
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
fn confirmed(plan: &Plan, allow: &mut Allow, yes: bool) -> Result<bool> {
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
        print_problems(&problems);
        return Ok(false);
    }
    if !plan.summary.has_changes() || yes {
        return Ok(true);
    }
    if !ask {
        print_problems(&[
            "there is no terminal to ask for confirmation (--yes runs without asking)".into(),
        ]);
        return Ok(false);
    }

    let target = show(&plan.target);
    let ok = if too_many {
        prompt(&format!(
            "This run DELETES {deletions} entries in {target}.\n\
             Type {deletions} to confirm, anything else cancels: "
        ))? == deletions.to_string()
    } else {
        let effect = match (deletions, plan.summary.overwrite.count) {
            _ if plan.deletions_postponed() => "deletes nothing".to_owned(),
            (0, 0) => "deletes and overwrites nothing".to_owned(),
            (d, o) => format!("deletes {d} and overwrites {o} entries"),
        };
        let answer = prompt(&format!("This run {effect} in {target}. Start? [y/N] "))?;
        matches!(answer.to_lowercase().as_str(), "y" | "yes")
    };
    if ok {
        *allow = assumed;
    } else {
        println!("Not started, nothing was changed.");
    }
    Ok(ok)
}

fn prompt(text: &str) -> Result<String> {
    print!("{text}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn execute_with_progress(
    found: &FoundJob,
    plan: &Plan,
    allow: &Allow,
    log: &RunLog,
) -> Result<std::result::Result<Report, RunError>> {
    let control = RunControl::default();
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        // The second signal ends the program at once, in case the device does not respond.
        signal_hook::flag::register_conditional_shutdown(signal, 130, Arc::clone(&control.cancel))
            .and_then(|_| signal_hook::flag::register(signal, Arc::clone(&control.cancel)))
            .context("setting up signal handling")?;
    }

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
    Ok(std::thread::scope(|s| {
        let ticker = live.then(|| s.spawn(progress));
        let result = execute(plan, &found.job, allow, &control, &on_event);
        done.store(true, Ordering::Relaxed);
        if let Some(t) = ticker {
            t.thread().unpark();
        }
        result
    }))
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
    if d.update_meta.count + d.set_dir_times.count > 0 {
        writeln!(
            out,
            "  {} metadata updated, {} directory times set",
            d.update_meta.count, d.set_dir_times.count
        )?;
    }
    let secs = r.duration.as_secs_f64();
    writeln!(
        out,
        "  time {secs:.1} s, {}/s including the wait for the device",
        human_bytes((bytes as f64 / secs.max(0.001)) as u64)
    )?;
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
