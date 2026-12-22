//! `artsync log`: past runs and what went wrong in them.

use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::Path;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use artsync_config::{Paths, load_settings};
use artsync_core::format::human_bytes;
use artsync_core::history::Record;
use artsync_core::log;
use artsync_core::runs::{self, Run};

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

pub fn cmd_log(a: LogArgs) -> Result<ExitCode> {
    let paths = Paths::from_env().context("HOME is not set")?;
    let mut runs = past_runs(&paths)?;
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

fn past_runs(paths: &Paths) -> Result<Vec<Run>> {
    let dirs = paths.all_logs_dirs(&load_settings(&paths.settings_file())?);
    runs::all(&paths.history_file(), &dirs).with_context(|| {
        format!(
            "reading {} and {}",
            show(&paths.history_file()),
            show(&dirs[0])
        )
    })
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
