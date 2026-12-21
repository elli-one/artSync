//! `artsync plan`: shows what a run would do.

use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use artsync_config::{DeleteMode, Job, Paths, load_job, load_tree};
use artsync_core::format::human_bytes;
use artsync_core::plan::Count;
use artsync_core::{Action, DiffKind, DiffReasons, Kind, Plan, PlanItem, PlanOptions, plan_job};

#[derive(clap::Args)]
pub struct PlanArgs {
    /// Job as listed by `artsync jobs` (`group/job`), or path to a job file (.json).
    job: String,
    /// Job directory (default: ~/.config/artsync/jobs).
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Print the complete plan as JSON.
    #[arg(long, conflicts_with_all = ["summary", "all"])]
    json: bool,
    /// Print only the summary, not the single actions.
    #[arg(long, conflicts_with = "all")]
    summary: bool,
    /// Also list directories whose time is only set because their contents change.
    #[arg(long)]
    all: bool,
    /// Number of threads per scan (default: number of CPUs).
    #[arg(long)]
    threads: Option<usize>,
    /// Show the first N scan errors.
    #[arg(long, default_value_t = 10)]
    show_errors: usize,
}

pub fn cmd_plan(a: PlanArgs) -> Result<ExitCode> {
    let (id, job) = find_job(&a.job, a.dir.as_deref())?;
    let opts = PlanOptions { threads: a.threads };
    let plan = crate::with_progress(!a.json, |control| plan_job(&id, &job, &opts, control))?;

    let stdout = io::stdout();
    let color = stdout.is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let mut out = BufWriter::new(stdout.lock());
    let printed = if a.json {
        serde_json::to_writer_pretty(&mut out, &plan)
            .map_err(io::Error::from)
            .and_then(|()| writeln!(out))
    } else {
        print_text(&mut out, &plan, &a, color)
    }
    .and_then(|()| out.flush());
    match printed {
        // The reader has seen enough, e.g. `artsync plan … | head`.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        r => r.context("writing the plan")?,
    }
    if !a.json {
        for e in plan.errors.iter().take(a.show_errors) {
            eprintln!("error: {}", printable(e));
        }
        if plan.errors.len() > a.show_errors {
            eprintln!("… {} more errors", plan.errors.len() - a.show_errors);
        }
    }
    Ok(if plan.is_clean() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// Finds a job by path, by ID (`group/job`) or by its unique name.
fn find_job(spec: &str, dir: Option<&Path>) -> Result<(String, Job)> {
    let path = Path::new(spec);
    if path.extension().is_some_and(|e| e == "json") || path.is_file() {
        let id = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        return Ok((id, load_job(path)?));
    }
    let dir = match dir {
        Some(d) => d.to_owned(),
        None => Paths::from_env().context("HOME is not set")?.jobs_dir(),
    };
    let tree = load_tree(&dir);
    if let Some(e) = tree.jobs.iter().find(|e| e.id() == spec) {
        return Ok((spec.to_owned(), e.job.clone()));
    }
    // A broken job file explains why the job is missing.
    let file = dir.join(format!("{spec}.json"));
    if file.is_file() {
        load_job(&file)?;
    }
    let mut named = tree.jobs.iter().filter(|e| e.job.name == spec);
    match (named.next(), named.next()) {
        (Some(e), None) => Ok((e.id(), e.job.clone())),
        (Some(a), Some(b)) => bail!(
            "several jobs are named {spec:?}, e.g. {} and {}",
            a.id(),
            b.id()
        ),
        _ => bail!("no job {spec:?} in {}", dir.display()),
    }
}

const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const BLUE: &str = "34";
const CYAN: &str = "36";
const DIM: &str = "2";

pub fn paint(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

fn print_text(out: &mut impl Write, plan: &Plan, a: &PlanArgs, color: bool) -> io::Result<()> {
    let paint = |code: &str, text: &str| paint(color, code, text);
    writeln!(
        out,
        "{} (dry run, nothing is changed)",
        printable(&plan.job_name)
    )?;
    writeln!(out, "  source  {}", show(&plan.source))?;
    writeln!(out, "  target  {}", show(&plan.target))?;
    writeln!(out)?;

    if !a.summary {
        let mut any = false;
        for item in &plan.items {
            if !a.all && is_consequence(item) {
                continue;
            }
            let (label, code) = label(item, plan.delete_mode);
            write!(
                out,
                "{}  {}",
                paint(code, &format!("{label:<9}")),
                describe(item)
            )?;
            let details = details(item);
            if !details.is_empty() {
                write!(out, "  {}", paint(DIM, &format!("({details})")))?;
            }
            writeln!(out)?;
            any = true;
        }
        if any {
            writeln!(out)?;
        }
    }

    let s = &plan.summary;
    if !s.has_changes() {
        writeln!(out, "Nothing to do.")?;
    }
    let mut line = |label: &str, c: Count, with_bytes: bool| -> io::Result<()> {
        if c.count == 0 {
            return Ok(());
        }
        write!(out, "  {label:<22}{:>10}", c.count)?;
        if with_bytes {
            write!(out, "  {:>12}", human_bytes(c.bytes))?;
        }
        writeln!(out)
    };
    let versioned = plan.delete_mode == DeleteMode::Versioned;
    let delete = |what: &str| {
        if versioned {
            format!("{what} to versions")
        } else {
            format!("delete {what}")
        }
    };
    line("rename (case)", s.rename_case, false)?;
    line("create directories", s.create_dir, false)?;
    line("copy new", s.copy_new, true)?;
    line("overwrite", s.overwrite, true)?;
    line("update metadata", s.update_meta, false)?;
    line(&delete("files"), s.delete_file, true)?;
    line(&delete("directories"), s.delete_dir, false)?;
    line("set directory times", s.set_dir_times, false)?;
    line("skipped", s.skip, false)?;
    line("conflicts", s.conflict, false)?;
    writeln!(out, "  {:<22}{:>10}", "unchanged", s.equal)?;
    if s.has_changes() {
        let sp = &plan.space;
        writeln!(
            out,
            "  {:<22}{:>10}  ({} available)",
            "space needed",
            human_bytes(sp.needed),
            human_bytes(sp.available)
        )?;
    }
    for w in &plan.warnings {
        let (label, code) = if w.is_serious() {
            ("warning:", RED)
        } else {
            ("note:", YELLOW)
        };
        writeln!(out, "{} {}", paint(code, label), printable(&w.to_string()))?;
    }
    Ok(())
}

/// A directory time that is only set because the run itself changes it.
fn is_consequence(item: &PlanItem) -> bool {
    item.action == Action::SetDirTimes
        && !matches!(&item.diff, DiffKind::Differs(r) if r.contains(DiffReasons::MTIME))
}

fn label(item: &PlanItem, mode: DeleteMode) -> (&'static str, &'static str) {
    let versioned = mode == DeleteMode::Versioned;
    match &item.action {
        Action::CreateDir => ("mkdir", GREEN),
        Action::CopyNew if item.kind.is_symlink() => ("link", GREEN),
        Action::CopyNew => ("copy", GREEN),
        Action::Overwrite => ("overwrite", BLUE),
        Action::UpdateMeta => ("metadata", CYAN),
        Action::SetDirTimes => ("dir time", CYAN),
        Action::RenameCase => ("rename", CYAN),
        Action::DeleteFile | Action::DeleteDir if versioned => ("version", RED),
        Action::DeleteFile => ("delete", RED),
        Action::DeleteDir => ("rmdir", RED),
        Action::Skip(_) => ("skip", DIM),
        Action::Conflict(_) => ("CONFLICT", YELLOW),
    }
}

fn describe(item: &PlanItem) -> String {
    let mut s = String::new();
    if let Some(from) = &item.rename_from {
        s = format!("{} → ", show(from));
    }
    s.push_str(&show(&item.rel_path));
    match &item.kind {
        Kind::Dir => s.push('/'),
        Kind::Symlink { target } if matches!(item.action, Action::CopyNew | Action::Overwrite) => {
            s.push_str(" → ");
            s.push_str(&show(target));
        }
        _ => {}
    }
    s
}

fn details(item: &PlanItem) -> String {
    let mut parts = Vec::new();
    match &item.action {
        Action::Skip(reason) => return reason.to_string(),
        Action::Conflict(why) => return printable(why),
        Action::CopyNew | Action::Overwrite | Action::DeleteFile if item.kind == Kind::File => {
            parts.push(human_bytes(item.bytes));
        }
        _ => {}
    }
    match &item.diff {
        DiffKind::Differs(r) if item.action != Action::RenameCase => {
            // A changed name is a separate item.
            let r = r.difference(DiffReasons::NAME_CASE);
            if !r.is_empty() {
                parts.push(r.names().join(", ").replace('_', " "));
            }
        }
        DiffKind::TypeMismatch { .. } => parts.push("type differs".into()),
        _ => {}
    }
    parts.join("; ")
}

pub fn show(path: &Path) -> String {
    printable(&path.to_string_lossy())
}

/// Names may contain control characters; they must not reach the terminal.
pub fn printable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}
