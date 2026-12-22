//! `artsync plan`: shows what a run would do.

use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use artsync_config::{DeleteMode, Job, Paths, SlowTarget, load_job, load_tree};
use artsync_core::format::human_bytes;
use artsync_core::history;
use artsync_core::plan::Count;
use artsync_core::saved::{self, TargetScan};
use artsync_core::{Action, DiffKind, DiffReasons, Kind, Plan, PlanItem, PlanOptions, plan_job};
use unicode_width::UnicodeWidthStr;

#[derive(clap::Args)]
pub struct PlanArgs {
    /// Jobs as listed by `artsync jobs` (`group/job`), groups, or paths to job files (.json).
    #[arg(required_unless_present = "all_jobs", value_name = "JOB")]
    jobs: Vec<String>,
    /// All jobs that are not disabled.
    #[arg(long, conflicts_with = "jobs")]
    all_jobs: bool,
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
    /// Delete surplus entries before copying (if there is not enough space otherwise).
    #[arg(long)]
    delete_first: bool,
    /// Number of threads per scan (default: 1 for a hard disk, one per CPU for an SSD).
    #[arg(long)]
    threads: Option<usize>,
    /// Scan the target even if the job uses fast mode.
    #[arg(long)]
    full_scan: bool,
    /// Show the first N scan errors.
    #[arg(long, default_value_t = 10)]
    show_errors: usize,
}

pub fn cmd_plan(a: PlanArgs) -> Result<ExitCode> {
    let selected = find_jobs(&a.jobs, a.all_jobs, a.dir.as_deref())?;
    if !selected.series {
        let codes = selected.jobs.iter().map(|f| plan_one(&a, f));
        let code = codes.sum::<Result<u8>>()?;
        return Ok(ExitCode::from(code));
    }
    if a.json {
        bail!("--json is only possible for a single job");
    }
    let mut code = selected.report();
    let count = selected.jobs.len();
    for (i, found) in selected.jobs.iter().enumerate() {
        if i > 0 {
            println!();
        }
        println!("[{}/{count}] {}", i + 1, printable(&found.id));
        code = code.max(plan_one(&a, found).unwrap_or_else(|e| {
            eprintln!("error: {}", printable(&format!("{e:#}")));
            2
        }));
    }
    Ok(ExitCode::from(code))
}

fn plan_one(a: &PlanArgs, found: &FoundJob) -> Result<u8> {
    let opts = plan_options(found, a.threads, a.delete_first, a.full_scan);
    let plan = crate::with_progress(!a.json, |control| {
        plan_job(&found.id, &found.job, &opts, control)
    })?;

    let stdout = io::stdout();
    let color = stdout.is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let mut out = BufWriter::new(stdout.lock());
    let printed = if a.json {
        serde_json::to_writer_pretty(&mut out, &plan)
            .map_err(io::Error::from)
            .and_then(|()| writeln!(out))
    } else {
        print_text(&mut out, &plan, a, color)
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
    Ok(u8::from(!plan.is_clean()))
}

pub struct FoundJob {
    pub id: String,
    pub job: Job,
    /// Absolute path of the job file; identifies the job in the history.
    pub file: PathBuf,
}

impl FoundJob {
    fn new(id: String, job: Job, file: &Path) -> Self {
        let file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_owned());
        Self { id, job, file }
    }
}

/// The options for `plan_job`, including the devices of the last run.
pub fn plan_options(
    found: &FoundJob,
    threads: Option<usize>,
    delete_first: bool,
    full_scan: bool,
) -> PlanOptions {
    let last = Paths::from_env()
        .and_then(|p| history::last_runs(&p.history_file()).ok())
        .and_then(|mut runs| runs.remove(&found.file));
    let (job, last) = (&found.job, last.as_ref());
    PlanOptions {
        threads,
        delete_first,
        // Only comparable as long as the paths are the same.
        last_source_device: last
            .filter(|r| r.source == job.source)
            .and_then(|r| r.source_device.clone()),
        last_target_device: last
            .filter(|r| r.target == job.target)
            .and_then(|r| r.target_device.clone()),
        saved_target: Paths::from_env().map(|p| saved_target(&p, found)),
        full_scan,
    }
}

/// Where the state of the target is kept for fast mode.
pub fn saved_target(paths: &Paths, found: &FoundJob) -> PathBuf {
    paths
        .targets_dir()
        .join(saved::file_name(&found.id, &found.file))
}

/// The jobs a command was called for.
pub struct Selected {
    pub jobs: Vec<FoundJob>,
    /// A group or several jobs, as opposed to a single one.
    pub series: bool,
    /// Disabled jobs of the groups.
    disabled: Vec<String>,
    /// Job files of the groups that cannot be read.
    errors: Vec<String>,
}

impl Selected {
    /// Prints what is left out and returns the exit code that is due to it.
    pub fn report(&self) -> u8 {
        for id in &self.disabled {
            eprintln!("skipped: {} is disabled", printable(id));
        }
        for e in &self.errors {
            eprintln!("error: {}", printable(e));
        }
        if self.errors.is_empty() { 0 } else { 2 }
    }
}

/// Finds jobs and groups (`group`, or `group/` if there is a job with the same ID).
/// No job is listed twice.
pub fn find_jobs(specs: &[String], all: bool, dir: Option<&Path>) -> Result<Selected> {
    let mut out = Selected {
        jobs: Vec::new(),
        series: all || specs.len() > 1,
        disabled: Vec::new(),
        errors: Vec::new(),
    };
    let is_file = |s: &str| Path::new(s).extension().is_some_and(|e| e == "json");
    let mut tree = None;
    // The empty group contains everything.
    let specs: Vec<&str> = if all {
        vec![""]
    } else {
        specs.iter().map(String::as_str).collect()
    };
    for spec in specs {
        if (!all && spec.is_empty()) || is_file(spec) || Path::new(spec).is_file() {
            out.jobs.push(find_job(spec, dir)?);
            continue;
        }
        let root = match dir {
            Some(d) => d.to_owned(),
            None => Paths::from_env().context("HOME is not set")?.jobs_dir(),
        };
        let tree = tree.get_or_insert_with(|| load_tree(&root));
        let is_job =
            tree.jobs.iter().any(|e| e.id() == spec) || root.join(format!("{spec}.json")).is_file();
        let group: Vec<&str> = spec.split('/').filter(|p| !p.is_empty()).collect();
        let members: Vec<_> = tree
            .jobs
            .iter()
            .filter(|e| {
                e.group
                    .iter()
                    .map(String::as_str)
                    .take(group.len())
                    .eq(group.iter().copied())
            })
            .collect();
        let folder = root.join(group.join("/"));
        let broken: Vec<_> = tree
            .errors
            .iter()
            .filter(|e| e.path().starts_with(&folder))
            .collect();
        if !all && (is_job || (members.is_empty() && broken.is_empty())) {
            out.jobs.push(find_job(spec, dir)?);
            continue;
        }
        if !all && !spec.ends_with('/') && tree.jobs.iter().any(|e| e.job.name == spec) {
            bail!(
                "{spec:?} is a group and the name of a job; use \"{spec}/\" or the ID of the job"
            );
        }
        out.series = true;
        out.errors.extend(broken.iter().map(ToString::to_string));
        for e in members {
            if e.job.enabled {
                out.jobs.push(FoundJob::new(e.id(), e.job.clone(), &e.path));
            } else {
                out.disabled.push(e.id());
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.jobs.retain(|j| seen.insert(j.file.clone()));
    for list in [&mut out.disabled, &mut out.errors] {
        list.sort();
        list.dedup();
    }
    Ok(out)
}

/// Writes rows with aligned columns. `style` may add colors to a cell (row, column, text).
pub fn write_columns<const N: usize>(
    out: &mut (impl Write + ?Sized),
    rows: &[[String; N]],
    style: impl Fn(usize, usize, &str) -> String,
) -> io::Result<()> {
    // Columns on the screen, not bytes or characters: `ü` may consist of two characters.
    let widths: [usize; N] =
        std::array::from_fn(|c| rows.iter().map(|r| r[c].width()).max().unwrap_or(0));
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            out.write_all(style(r, c, cell).as_bytes())?;
            if c + 1 < N {
                write!(out, "{:pad$}  ", "", pad = widths[c] - cell.width())?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

/// Finds a job by path, by ID (`group/job`) or by its unique name.
pub fn find_job(spec: &str, dir: Option<&Path>) -> Result<FoundJob> {
    let path = Path::new(spec);
    if path.extension().is_some_and(|e| e == "json") || path.is_file() {
        let id = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        return Ok(FoundJob::new(id, load_job(path)?, path));
    }
    let dir = match dir {
        Some(d) => d.to_owned(),
        None => Paths::from_env().context("HOME is not set")?.jobs_dir(),
    };
    let tree = load_tree(&dir);
    if let Some(e) = tree.jobs.iter().find(|e| e.id() == spec) {
        return Ok(FoundJob::new(spec.to_owned(), e.job.clone(), &e.path));
    }
    // A broken job file explains why the job is missing.
    let file = dir.join(format!("{spec}.json"));
    if file.is_file() {
        load_job(&file)?;
    }
    let mut named = tree.jobs.iter().filter(|e| e.job.name == spec);
    match (named.next(), named.next()) {
        (Some(e), None) => Ok(FoundJob::new(e.id(), e.job.clone(), &e.path)),
        (Some(a), Some(b)) => bail!(
            "several jobs are named {spec:?}, e.g. {} and {}",
            a.id(),
            b.id()
        ),
        _ => bail!("no job {spec:?} in {}", dir.display()),
    }
}

pub const RED: &str = "31";
pub const GREEN: &str = "32";
pub const YELLOW: &str = "33";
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
    writeln!(
        out,
        "{} (dry run, nothing is changed)",
        printable(&plan.job_name)
    )?;
    print_paths(out, plan)?;

    if !a.summary {
        let mut any = false;
        for item in &plan.items {
            if !a.all && is_consequence(item) {
                continue;
            }
            print_item(out, plan, item, color)?;
            any = true;
        }
        if any {
            writeln!(out)?;
        }
    }

    print_summary(out, plan, color)
}

pub fn print_paths(out: &mut impl Write, plan: &Plan) -> io::Result<()> {
    writeln!(out, "  source  {}", show(&plan.source))?;
    writeln!(out, "  target  {}", show(&plan.target))?;
    if let Some(s) = &plan.scan {
        writeln!(out, "  scan    {s}")?;
    }
    if plan.target_scan != TargetScan::Full {
        writeln!(
            out,
            "  fast    {}",
            printable(&plan.target_scan.to_string())
        )?;
    }
    if !plan.deviations.is_empty() {
        writeln!(
            out,
            "  changed by something else since the last run: {} entries in the target",
            plan.deviations.len()
        )?;
        for p in plan.deviations.iter().take(5) {
            writeln!(out, "    {}", show(p))?;
        }
    }
    if plan.write_mode.automatic || plan.write_mode.mode != SlowTarget::Off {
        writeln!(out, "  writes  {}", plan.write_mode)?;
    }
    writeln!(out)
}

pub fn print_item(
    out: &mut impl Write,
    plan: &Plan,
    item: &PlanItem,
    color: bool,
) -> io::Result<()> {
    let paint = |code: &str, text: &str| paint(color, code, text);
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
    Ok(())
}

/// Number of entries per action, space and warnings.
pub fn print_summary(out: &mut impl Write, plan: &Plan, color: bool) -> io::Result<()> {
    let paint = |code: &str, text: &str| paint(color, code, text);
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
    line("hard links", s.hard_link, false)?;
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
        Action::HardLink => ("hardlink", BLUE),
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
    if let Some(to) = &item.link_to {
        s.push_str(" = ");
        s.push_str(&show(to));
    }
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
