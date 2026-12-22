mod history;
mod import;
mod jobs;
mod plan;
mod run;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use artsync_config::{FilterOptions, FilterSyntax, SymlinkMode, load_job};
use artsync_core::format::human_bytes;
use artsync_core::mounts::Mounts;
use artsync_core::scan::{ScanControl, scan_with_control};
use artsync_core::storage::ScanThreads;
use artsync_core::{Filter, ScanOptions, ScanStats};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(name = "artsync", version, about = "Mirror backup tool for Linux")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scan a directory and print statistics (benchmark).
    Scan(ScanArgs),
    /// Show what a run of jobs or groups would do (dry run); nothing is changed.
    Plan(plan::PlanArgs),
    /// Execute jobs or groups: make the target a mirror of the source.
    Run(run::RunArgs),
    /// Show past runs, their results and logs.
    Log(history::LogArgs),
    /// List configured items as a table.
    #[command(subcommand)]
    List(ListCommand),
    /// List the IDs of the configured jobs, as used by `plan` and `run`.
    Jobs(jobs::JobsArgs),
    /// Take over jobs of other programs.
    #[command(subcommand)]
    Import(ImportCommand),
    /// Check a job file for errors.
    Check {
        /// Path to a job file (.json).
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum ListCommand {
    /// Jobs with name, source, target and last run, sorted by name.
    Jobs(jobs::JobsArgs),
}

#[derive(Subcommand)]
enum ImportCommand {
    /// FreeFileSync jobs; the original files are only read.
    Ffs(import::FfsArgs),
}

#[derive(clap::Args)]
struct ScanArgs {
    /// Directory to scan.
    path: Option<PathBuf>,
    /// Use source and filters of this job file instead of PATH.
    #[arg(long, conflicts_with_all = ["include", "exclude", "syntax"])]
    job: Option<PathBuf>,
    /// Include pattern (repeatable). Default: everything.
    #[arg(long)]
    include: Vec<String>,
    /// Exclude pattern (repeatable).
    #[arg(long)]
    exclude: Vec<String>,
    /// Pattern syntax.
    #[arg(long, value_enum, default_value_t = Syntax::Glob)]
    syntax: Syntax,
    /// Match patterns case-sensitively.
    #[arg(long)]
    case_sensitive: bool,
    /// Number of threads (default: 1 for a hard disk, one per CPU for an SSD).
    #[arg(long)]
    threads: Option<usize>,
    /// Descend into other filesystems (mount points).
    #[arg(long)]
    cross_fs: bool,
    /// How to treat symlinks.
    #[arg(long, value_enum, default_value_t = Links::CopyLink)]
    symlinks: Links,
    /// Use attributes cached by the kernel (AT_STATX_DONT_SYNC); much faster on SMB/NFS.
    #[arg(long)]
    cached_stat: bool,
    /// Print every entry.
    #[arg(long)]
    list: bool,
    /// Print statistics as JSON.
    #[arg(long)]
    json: bool,
    /// Show the first N errors.
    #[arg(long, default_value_t = 10)]
    show_errors: usize,
}

#[derive(Clone, Copy, ValueEnum)]
enum Syntax {
    Glob,
    Ffs,
}

#[derive(Clone, Copy, ValueEnum)]
enum Links {
    CopyLink,
    Follow,
    Skip,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Scan(a) => cmd_scan(a),
        Command::Plan(a) => plan::cmd_plan(a),
        Command::Run(a) => run::cmd_run(a),
        Command::Log(a) => history::cmd_log(a),
        Command::List(ListCommand::Jobs(a)) => jobs::cmd_list_jobs(a),
        Command::Jobs(a) => jobs::cmd_jobs(a),
        Command::Import(ImportCommand::Ffs(a)) => import::cmd_ffs(a),
        Command::Check { file } => {
            let job = load_job(&file)?;
            println!(
                "ok: {} ({} → {})",
                job.name,
                job.source.display(),
                job.target.display()
            );
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Shows the number of scanned entries on stderr (if it is a terminal) while `f` runs.
fn with_progress<T>(enabled: bool, f: impl FnOnce(&ScanControl) -> T) -> T {
    with_control(enabled, ScanControl::default(), f)
}

fn with_control<T>(enabled: bool, control: ScanControl, f: impl FnOnce(&ScanControl) -> T) -> T {
    let control = Arc::new(control);
    let done = Arc::new(AtomicBool::new(false));
    let show = enabled && std::io::IsTerminal::is_terminal(&std::io::stderr());
    let ticker = show.then(|| {
        let (control, done) = (Arc::clone(&control), Arc::clone(&done));
        std::thread::spawn(move || {
            let mut last = ScanControl::default().describe();
            while !done.load(Ordering::Relaxed) {
                std::thread::park_timeout(Duration::from_millis(250));
                let now = control.describe();
                if now != last {
                    eprint!("\r  {now} …\x1b[K");
                    last = now;
                }
            }
            eprint!("\r\x1b[K");
        })
    });
    let result = f(&control);
    done.store(true, Ordering::Relaxed);
    if let Some(t) = ticker {
        t.thread().unpark();
        let _ = t.join();
    }
    result
}

fn cmd_scan(a: ScanArgs) -> Result<ExitCode> {
    let (root, filter_opts, mut opts) = if let Some(job_file) = &a.job {
        let job = load_job(job_file)?;
        let opts = ScanOptions {
            one_filesystem: job.behaviour.one_filesystem,
            symlinks: job.behaviour.symlinks,
            ..ScanOptions::default()
        };
        (job.source, job.filter, opts)
    } else {
        let Some(path) = a.path.clone() else {
            bail!("either PATH or --job is required");
        };
        let filter = FilterOptions {
            syntax: match a.syntax {
                Syntax::Glob => FilterSyntax::Glob,
                Syntax::Ffs => FilterSyntax::Ffs,
            },
            include: if a.include.is_empty() {
                vec!["*".into()]
            } else {
                a.include.clone()
            },
            exclude: a.exclude.clone(),
            case_sensitive: a.case_sensitive,
            ..FilterOptions::default()
        };
        let opts = ScanOptions {
            one_filesystem: !a.cross_fs,
            symlinks: match a.symlinks {
                Links::CopyLink => SymlinkMode::CopyLink,
                Links::Follow => SymlinkMode::Follow,
                Links::Skip => SymlinkMode::Skip,
            },
            ..ScanOptions::default()
        };
        (path, filter, opts)
    };
    // An error is reported by the scan.
    let real = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let threads = ScanThreads::choose(&real, &Mounts::read(), a.threads);
    opts.threads = threads.option();
    opts.cached_metadata = a.cached_stat;
    let filter = Filter::new(&filter_opts)?;

    let result = with_progress(!a.json && !a.list, |control| {
        scan_with_control(&root, &filter, &opts, control)
    })?;

    if a.list {
        for e in &result.entries {
            println!("{}", e.rel_path.display());
        }
    }
    if a.json {
        println!("{}", serde_json::to_string_pretty(&result.stats)?);
    } else {
        print_stats(&root, &result.stats);
        println!("  threads    {threads}");
    }
    for err in result.errors.iter().take(a.show_errors) {
        eprintln!("error: {err}");
    }
    if result.errors.len() > a.show_errors {
        eprintln!("… {} more errors", result.errors.len() - a.show_errors);
    }
    Ok(if result.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn print_stats(root: &std::path::Path, s: &ScanStats) {
    let secs = s.duration.as_secs_f64().max(1e-9);
    println!("{}", root.display());
    println!("  files      {:>12}", s.files);
    println!("  dirs       {:>12}", s.dirs);
    println!("  symlinks   {:>12}", s.symlinks);
    if s.others > 0 {
        println!("  special    {:>12}", s.others);
    }
    println!("  size       {:>12}", human_bytes(s.bytes));
    println!("  excluded   {:>12}", s.excluded);
    if s.other_fs_skipped > 0 {
        println!("  other fs   {:>12}  (not entered)", s.other_fs_skipped);
    }
    if s.errors > 0 {
        println!("  errors     {:>12}", s.errors);
    }
    println!(
        "  time       {:>12}  ({:.0} entries/s)",
        format!("{:.3} s", s.duration.as_secs_f64()),
        s.entries() as f64 / secs
    );
}
