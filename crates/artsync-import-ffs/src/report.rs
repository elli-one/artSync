//! The report about an import as text.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use artsync_core::names::{show, visible};

use crate::{Import, Level, Message, Outcome};

fn paint(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

/// Saves the report as `import-<date>.log` in the state directory.
pub fn save_report(dir: &Path, text: &[u8]) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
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

/// Writes what is or would be imported, and what differs from FreeFileSync.
pub fn write_report(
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
        format!("{label} {}", visible(&m.text))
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
            visible(&j.id())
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
            Err(e) => writeln!(out, "           {}", visible(e))?,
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
            visible(&why.to_string())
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
