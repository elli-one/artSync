//! `artsync list jobs` and `artsync jobs`: the configured jobs.

use std::collections::HashMap;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use artsync_config::{JobEntry, JobTree, Paths, load_tree};
use artsync_core::history::{self, Record};
use unicode_width::UnicodeWidthStr;

use crate::plan::{printable, show};

#[derive(clap::Args)]
pub struct JobsArgs {
    /// Job directory (default: ~/.config/artsync/jobs).
    #[arg(long)]
    dir: Option<PathBuf>,
}

/// One line per job with its ID, sorted by group.
pub fn cmd_jobs(a: JobsArgs) -> Result<ExitCode> {
    list(a, |out, tree| {
        for e in &tree.jobs {
            let state = if e.job.enabled { "" } else { "  [disabled]" };
            writeln!(
                out,
                "{:<40} {} → {}{state}",
                e.id(),
                show(&e.job.source),
                show(&e.job.target)
            )?;
        }
        Ok(())
    })
}

/// Table with aligned columns, sorted by name.
pub fn cmd_list_jobs(a: JobsArgs) -> Result<ExitCode> {
    let runs = match Paths::from_env() {
        Some(p) => {
            let file = p.history_file();
            history::last_runs(&file).with_context(|| format!("reading {}", file.display()))?
        }
        None => HashMap::new(),
    };
    list(a, |out, tree| write_table(out, &tree.jobs, &runs))
}

/// Loads the jobs, prints them with `print` and reports broken job files.
fn list(
    a: JobsArgs,
    print: impl FnOnce(&mut dyn Write, &JobTree) -> io::Result<()>,
) -> Result<ExitCode> {
    let dir = match a.dir {
        Some(d) => d,
        None => Paths::from_env().context("HOME is not set")?.jobs_dir(),
    };
    let tree = load_tree(&dir);
    let mut out = BufWriter::new(io::stdout().lock());
    let printed = if tree.jobs.is_empty() && tree.errors.is_empty() {
        writeln!(out, "no jobs in {}", show(&dir))
    } else {
        print(&mut out, &tree)
    }
    .and_then(|()| out.flush());
    match printed {
        // The reader has seen enough, e.g. `artsync list jobs | head`.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        r => r.context("writing the job list")?,
    }
    for err in &tree.errors {
        eprintln!("error: {err}");
    }
    Ok(if tree.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn write_table(
    out: &mut dyn Write,
    jobs: &[JobEntry],
    runs: &HashMap<PathBuf, Record>,
) -> io::Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let mut jobs: Vec<&JobEntry> = jobs.iter().collect();
    jobs.sort_by_cached_key(|e| (e.job.name.to_lowercase(), e.id()));

    let mut rows = vec![["NAME", "SOURCE", "TARGET", "LAST RUN"].map(str::to_owned)];
    rows.extend(jobs.iter().map(|e| {
        let mut last = last_run(e, runs).unwrap_or_else(|| "never".into());
        if !e.job.enabled {
            last.push_str("  [disabled]");
        }
        [
            printable(&e.job.name),
            show(&e.job.source),
            show(&e.job.target),
            last,
        ]
    }));
    // Columns on the screen, not bytes or characters: `ü` may consist of two characters.
    let widths: [usize; 4] =
        std::array::from_fn(|c| rows.iter().map(|r| r[c].width()).max().unwrap_or(0));
    for row in &rows {
        let (last, cells) = row.split_last().expect("a row has four cells");
        for (cell, width) in cells.iter().zip(widths) {
            write!(out, "{cell}{:pad$}  ", "", pad = width - cell.width())?;
        }
        writeln!(out, "{last}")?;
    }
    Ok(())
}

/// When the job was last executed, and with which result. A dry run does not count.
fn last_run(job: &JobEntry, runs: &HashMap<PathBuf, Record>) -> Option<String> {
    let file = std::fs::canonicalize(&job.path).ok()?;
    let r = runs.get(&file)?;
    let time = r.started.to_zoned_datetime(jiff::tz::TimeZone::system());
    Some(format!("{}  {}", time.strftime("%Y-%m-%d %H:%M"), r.status))
}
