//! `artsync import ffs`: takes over FreeFileSync jobs.

use std::collections::HashMap;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use artsync_config::Paths;
use artsync_import_ffs::{Import, Level, Message, Outcome, read_dir};

use crate::plan::{paint, printable, show};

#[derive(clap::Args)]
pub struct FfsArgs {
    /// Folder with FreeFileSync jobs (.ffs_gui, .ffs_batch); subfolders become groups.
    root: PathBuf,
    /// Job directory to import into (default: ~/.config/artsync/jobs).
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Only show what would be imported.
    #[arg(long)]
    dry_run: bool,
    /// Replace existing jobs that differ. By default they are kept.
    #[arg(long)]
    overwrite: bool,
}

pub fn cmd_ffs(a: FfsArgs) -> Result<ExitCode> {
    let dir = match a.dir {
        Some(d) => d,
        None => Paths::from_env().context("HOME is not set")?.jobs_dir(),
    };
    let import = read_dir(&a.root).with_context(|| show(&a.root))?;
    // Everything is written before anything is printed, so a closed pipe
    // (`… | head`) cannot stop the import halfway.
    let results: Vec<_> = import
        .jobs
        .iter()
        .map(|j| {
            j.write(&dir, a.overwrite, a.dry_run)
                .map_err(|e| e.to_string())
        })
        .collect();
    let report =
        |out: &mut dyn Write, color| print(out, &import, &results, &a.root, &dir, a.dry_run, color);
    // It says what differs from FreeFileSync, which may only matter much later.
    let saved = (!a.dry_run).then(|| {
        let mut text = Vec::new();
        report(&mut text, false)?;
        save_report(&text)
    });
    let color =
        io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let mut out = io::stdout().lock();
    let printed = report(&mut out, color).and_then(|()| match &saved {
        Some(Ok(file)) => writeln!(out, "Report: {}", show(file)),
        _ => Ok(()),
    });
    match printed {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        r => r.context("writing the report")?,
    }
    if let Some(Err(e)) = &saved {
        eprintln!("error: the report could not be saved: {e}");
    }
    let failed = matches!(saved, Some(Err(_)))
        || !import.failures.is_empty()
        || results.iter().any(Result::is_err);
    Ok(if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// Saves the report as `import-<date>.log` in the state directory.
fn save_report(text: &[u8]) -> io::Result<PathBuf> {
    let dir = Paths::from_env()
        .ok_or_else(|| io::Error::other("HOME is not set"))?
        .state_dir;
    std::fs::create_dir_all(&dir)?;
    let now = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d_%H%M%S")
        .to_string();
    let mut n = 1;
    loop {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let path = dir.join(format!("import-{now}{suffix}.log"));
        // Commands and paths are nobody else's business.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        match options.open(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            f => {
                f?.write_all(text)?;
                return Ok(path);
            }
        }
    }
}

fn print(
    out: &mut dyn Write,
    import: &Import,
    results: &[Result<Outcome, String>],
    root: &Path,
    dir: &Path,
    dry_run: bool,
    color: bool,
) -> io::Result<()> {
    let message = |m: &Message| {
        let label = match m.level {
            Level::Warning => paint(color, "33", "warning:"),
            Level::Note => paint(color, "2", "note:"),
        };
        format!("{label} {}", printable(&m.text))
    };
    writeln!(out, "FreeFileSync jobs from {}", show(root))?;
    writeln!(
        out,
        "{} {}\n",
        if dry_run {
            "Dry run, nothing is written to"
        } else {
            "Importing into"
        },
        show(dir)
    )?;

    // What applies to every job is printed only once.
    let mut count: HashMap<&Message, usize> = HashMap::new();
    for m in import.jobs.iter().flat_map(|j| &j.messages) {
        *count.entry(m).or_default() += 1;
    }
    let is_common = |m: &Message| import.jobs.len() > 1 && count[m] == import.jobs.len();

    let mut totals = [0usize; 4];
    for (j, result) in import.jobs.iter().zip(results) {
        let (label, code) = match result {
            Ok(Outcome::Created) => ("new", "32"),
            Ok(Outcome::Overwritten) => ("overwrite", "33"),
            Ok(Outcome::Unchanged) => ("unchanged", "2"),
            Ok(Outcome::Kept) => ("kept", "33"),
            Err(_) => ("FAILED", "31"),
        };
        if let Ok(o) = result {
            totals[*o as usize] += 1;
        }
        let state = if j.job.enabled { "" } else { "  [disabled]" };
        writeln!(
            out,
            "{}  {}{state}",
            paint(color, code, &format!("{label:<9}")),
            printable(&j.id())
        )?;
        writeln!(
            out,
            "           {} → {}",
            show(&j.job.source),
            show(&j.job.target)
        )?;
        match result {
            Ok(Outcome::Kept) => writeln!(
                out,
                "           a different job with this name exists (replace it with --overwrite)"
            )?,
            Err(e) => writeln!(out, "           {}", printable(e))?,
            _ => {}
        }
        for m in j.messages.iter().filter(|m| !is_common(m)) {
            writeln!(out, "           {}", message(m))?;
        }
    }
    for (file, why) in &import.failures {
        writeln!(
            out,
            "{}  {}\n           {}",
            paint(color, "31", "FAILED   "),
            show(file),
            printable(&why.to_string())
        )?;
    }
    if let Some(j) = import.jobs.first()
        && j.messages.iter().any(is_common)
    {
        writeln!(out, "\nFor all jobs:")?;
        for m in j.messages.iter().filter(|m| is_common(m)) {
            writeln!(out, "  {}", message(m))?;
        }
    }
    let [created, overwritten, unchanged, kept] = totals;
    let failed = import.failures.len() + results.iter().filter(|r| r.is_err()).count();
    if import.jobs.is_empty() && failed == 0 {
        return writeln!(out, "No FreeFileSync jobs found.");
    }
    writeln!(
        out,
        "\n{created} new, {overwritten} overwritten, {unchanged} unchanged, {kept} kept, {failed} failed"
    )
}
