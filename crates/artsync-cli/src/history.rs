//! `artsync log`: past runs and what went wrong in them.

use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use artsync_config::{Paths, load_settings};
use artsync_core::format::human_bytes;
use artsync_core::history::{self, Record};
use artsync_core::log;

use crate::plan::{GREEN, RED, YELLOW, paint, printable, show, write_columns};

#[derive(clap::Args)]
pub struct LogArgs {
    /// Only runs of this job or group (`group/job`, `group`, the name of a job or the path of
    /// a job file).
    job: Option<String>,
    /// Number of runs shown.
    #[arg(short = 'n', long, default_value_t = 20, value_name = "N")]
    lines: usize,
    /// Only runs that were not successful.
    #[arg(long)]
    problems: bool,
    /// Show errors, warnings and conflicts of the last of these runs.
    #[arg(long)]
    last: bool,
    /// Open the log of the last of these runs in the browser.
    #[arg(long, conflicts_with = "last")]
    open: bool,
}

/// A run from the history or, if it did not get there, from its log.
struct Run {
    started: jiff::Timestamp,
    job_file: PathBuf,
    job_id: String,
    job_name: String,
    status: String,
    record: Option<Record>,
    log: Option<PathBuf>,
}

impl Run {
    fn matches(&self, spec: &str) -> bool {
        let group = spec.trim_end_matches('/');
        self.job_id == spec
            || self.job_name == spec
            || self
                .job_id
                .strip_prefix(group)
                .is_some_and(|r| r.starts_with('/'))
            || (spec.ends_with(".json")
                && std::fs::canonicalize(spec).is_ok_and(|p| p == self.job_file))
    }
}

pub fn cmd_log(a: LogArgs) -> Result<ExitCode> {
    let paths = Paths::from_env().context("HOME is not set")?;
    let mut runs = all_runs(&paths)?;
    if let Some(spec) = &a.job {
        runs.retain(|r| r.matches(spec));
    }
    if a.problems {
        runs.retain(|r| r.status != "success");
    }
    if a.open {
        return open(runs.last());
    }
    let color =
        io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let mut out = BufWriter::new(io::stdout().lock());
    let printed = match runs.last() {
        None => writeln!(out, "no runs found"),
        Some(run) if a.last => print_last(&mut out, run, color),
        Some(_) => {
            let first = runs.len().saturating_sub(a.lines);
            print_table(&mut out, &runs[first..], color)
        }
    }
    .and_then(|()| out.flush());
    match printed {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        r => r.context("reading the logs")?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Oldest first.
fn all_runs(paths: &Paths) -> Result<Vec<Run>> {
    let file = paths.history_file();
    let records =
        history::all_runs(&file).with_context(|| format!("reading {}", file.display()))?;
    let mut runs: Vec<Run> = records
        .into_iter()
        .map(|r| Run {
            started: r.started,
            job_file: r.job_file.clone(),
            job_id: r.job_id.clone(),
            job_name: r.job_name.clone(),
            status: r.status.to_string(),
            log: r.log.clone().filter(|l| l.exists()),
            record: Some(r),
        })
        .collect();
    let dir = paths.logs_dir(&load_settings(&paths.settings_file())?);
    let known: std::collections::HashSet<PathBuf> = runs
        .iter()
        .filter_map(|r| Some(r.log.as_ref()?.with_extension("")))
        .collect();
    // Runs that crashed or did not start after the commands of the job.
    let logs = log::list(&dir).with_context(|| format!("reading {}", dir.display()))?;
    runs.extend(
        logs.into_iter()
            .filter(|l| !known.contains(&l.file.with_extension("")))
            .map(|l| Run {
                started: l.started,
                job_file: l.job_file,
                job_id: l.job_id,
                job_name: l.job_name,
                status: l.status,
                record: None,
                log: Some(l.file),
            }),
    );
    runs.sort_by_key(|r| r.started);
    Ok(runs)
}

fn when(t: jiff::Timestamp) -> String {
    t.to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

fn status_color(status: &str) -> &'static str {
    match status {
        "success" => GREEN,
        "warnings" | "running" => YELLOW,
        _ => RED,
    }
}

fn duration(ms: u64) -> String {
    let s = Duration::from_millis(ms).as_secs();
    match s {
        0..60 => format!("{:.1} s", ms as f64 / 1000.0),
        60..3600 => format!("{}:{:02} min", s / 60, s % 60),
        _ => format!("{}:{:02} h", s / 3600, s / 60 % 60),
    }
}

fn print_table(out: &mut impl Write, runs: &[Run], color: bool) -> io::Result<()> {
    let head = [
        "STARTED", "JOB", "RESULT", "COPIED", "DELETED", "SIZE", "TIME", "LOG",
    ];
    let mut rows = vec![head.map(str::to_owned)];
    for r in runs {
        let number = |f: fn(&Record) -> String| r.record.as_ref().map_or("-".into(), f);
        rows.push([
            when(r.started),
            printable(&r.job_id),
            r.status.replace('_', " "),
            number(|r| (r.copied + r.overwritten).to_string()),
            number(|r| r.deleted.to_string()),
            number(|r| human_bytes(r.bytes)),
            number(|r| duration(r.duration_ms)),
            r.log.as_deref().map_or("-".into(), show),
        ]);
    }
    write_columns(out, &rows, |row, column, cell| {
        if row > 0 && column == 2 {
            paint(color, status_color(&runs[row - 1].status), cell)
        } else {
            cell.to_owned()
        }
    })
}

fn print_last(out: &mut impl Write, run: &Run, color: bool) -> io::Result<()> {
    writeln!(
        out,
        "{}  {}  {}",
        when(run.started),
        printable(&run.job_id),
        paint(color, status_color(&run.status), &run.status)
    )?;
    if let Some(r) = &run.record {
        writeln!(
            out,
            "  {} copied, {} overwritten ({}), {} deleted, {} errors, {} warnings, {}",
            r.copied,
            r.overwritten,
            human_bytes(r.bytes),
            r.deleted,
            r.errors,
            r.warnings,
            duration(r.duration_ms)
        )?;
        if let Some(why) = &r.reason {
            writeln!(out, "  {}", printable(why))?;
        }
    }
    let Some(log) = &run.log else {
        return writeln!(out, "  the log was not kept");
    };
    for p in log::problems(log)? {
        let code = if p.serious { RED } else { YELLOW };
        writeln!(
            out,
            "  {} {}",
            paint(color, code, &format!("{}:", p.kind)),
            printable(&p.text)
        )?;
    }
    writeln!(out, "  log  {}", show(log))
}

fn open(run: Option<&Run>) -> Result<ExitCode> {
    let Some(run) = run else {
        bail!("no runs found")
    };
    let Some(log) = &run.log else {
        bail!("the log of the last run was not kept (see `artsync log --problems`)")
    };
    println!("{}", show(log));
    let status = open_with("xdg-open", log).context("starting xdg-open")?;
    if !status.success() {
        bail!("xdg-open could not open the log");
    }
    Ok(ExitCode::SUCCESS)
}

fn open_with(program: &str, file: &Path) -> io::Result<std::process::ExitStatus> {
    std::process::Command::new(program)
        .arg(file)
        .stdin(Stdio::null())
        .status()
}
