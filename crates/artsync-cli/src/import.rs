//! `artsync import ffs`: takes over FreeFileSync jobs.

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use artsync_config::Paths;
use artsync_import_ffs::{read_dir, save_report, write_report};

use crate::plan::show;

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
    let report = |out: &mut dyn Write, color| {
        write_report(out, &import, &results, &a.root, &dir, a.dry_run, color)
    };
    // It says what differs from FreeFileSync, which may only matter much later.
    let saved = (!a.dry_run).then(|| {
        let mut text = Vec::new();
        report(&mut text, false)?;
        save_report(
            &Paths::from_env().context("HOME is not set")?.state_dir,
            &text,
        )
        .context("writing the file")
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
        eprintln!("error: the report could not be saved: {e:#}");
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
