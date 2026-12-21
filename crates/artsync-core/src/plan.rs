//! Turns a comparison into an ordered list of actions (see
//! `doc/spec/04-vergleich-und-plan.md`). Nothing is executed here.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use artsync_config::{CompareMethod, DeleteMode, Job, OwnerMode, SymlinkMode};
use serde::Serialize;

use crate::compare::{
    CompareOptions, Comparison, DiffItem, DiffKind, DiffReasons, Hold, SkipReason, XattrSelection,
    compare,
};
use crate::entry::{Entry, Kind, ser_opt_path, ser_path};
use crate::filter::{Filter, FilterError};
use crate::format::human_bytes;
use crate::scan::{ScanControl, ScanError, ScanOptions, ScanResult, scan_with_control};
use crate::target::TargetInfo;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    CreateDir,
    /// Copy a file or create a symlink.
    CopyNew,
    /// Copy the contents again (for symlinks: create the link again).
    Overwrite,
    /// Adjust permissions, owner or attributes; for directories also the time.
    UpdateMeta,
    /// Set the time of a directory, because it differs or because the run changes it.
    SetDirTimes,
    /// Rename from `rename_from`; only the case of the name changes.
    RenameCase,
    /// Remove a file, symlink or special file (or move it to the versions).
    DeleteFile,
    DeleteDir,
    Skip(SkipReason),
    /// Needs a decision by the user; nothing is done.
    Conflict(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanItem {
    /// Path on the target at the time the item is executed: renames come first, so
    /// parent directories already have the spelling of the source.
    #[serde(serialize_with = "ser_path")]
    pub rel_path: PathBuf,
    /// Set for `RenameCase`.
    #[serde(
        serialize_with = "ser_opt_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub rename_from: Option<PathBuf>,
    /// Type of the entry the action applies to.
    pub kind: Kind,
    pub diff: DiffKind,
    pub action: Action,
    /// Set by the user (GUI), overrides `action`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_override: Option<Action>,
    /// Bytes to copy or, for deletions, the size of the deleted file.
    pub bytes: u64,
    /// Bytes that become available on the target through this item.
    pub frees: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Count {
    pub count: u64,
    pub bytes: u64,
}

impl Count {
    fn add(&mut self, bytes: u64) {
        self.count += 1;
        self.bytes += bytes;
    }
}

/// Number of items and bytes per action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PlanSummary {
    pub create_dir: Count,
    pub copy_new: Count,
    pub overwrite: Count,
    pub update_meta: Count,
    pub set_dir_times: Count,
    pub rename_case: Count,
    pub delete_file: Count,
    pub delete_dir: Count,
    pub skip: Count,
    pub conflict: Count,
    /// Entries without any difference; they have no plan item.
    pub equal: u64,
}

impl PlanSummary {
    fn add(&mut self, item: &PlanItem) {
        let c = match item.action {
            Action::CreateDir => &mut self.create_dir,
            Action::CopyNew => &mut self.copy_new,
            Action::Overwrite => &mut self.overwrite,
            Action::UpdateMeta => &mut self.update_meta,
            Action::SetDirTimes => &mut self.set_dir_times,
            Action::RenameCase => &mut self.rename_case,
            Action::DeleteFile => &mut self.delete_file,
            Action::DeleteDir => &mut self.delete_dir,
            Action::Skip(_) => &mut self.skip,
            Action::Conflict(_) => &mut self.conflict,
        };
        c.add(item.bytes);
    }

    pub fn deletions(&self) -> u64 {
        self.delete_file.count + self.delete_dir.count
    }

    /// Does the plan change anything on the target?
    pub fn has_changes(&self) -> bool {
        [
            self.create_dir,
            self.copy_new,
            self.overwrite,
            self.update_meta,
            self.set_dir_times,
            self.rename_case,
            self.delete_file,
            self.delete_dir,
        ]
        .iter()
        .any(|c| c.count > 0)
    }
}

/// Things the user should know before running the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyWarning {
    SourceEmpty,
    /// More than `safety.max_delete_percent` of the target would be deleted.
    ManyDeletions {
        deletions: u64,
        total: u64,
        max_percent: u8,
    },
    NotEnoughSpace {
        needed: u64,
        reserve: u64,
        available: u64,
    },
    /// The target does not exist yet; is the right device mounted?
    TargetMissing,
    /// Permissions and owner are ignored, because the target cannot store them.
    PermissionsNotSupported {
        fs_type: String,
    },
    XattrsNotSupported {
        fs_type: String,
    },
}

impl SafetyWarning {
    /// Would executing the plan be stopped or go wrong?
    pub fn is_serious(&self) -> bool {
        matches!(
            self,
            Self::SourceEmpty | Self::ManyDeletions { .. } | Self::NotEnoughSpace { .. }
        )
    }
}

impl std::fmt::Display for SafetyWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceEmpty => f.write_str("the source is empty; is it mounted?"),
            Self::ManyDeletions {
                deletions,
                total,
                max_percent,
            } => write!(
                f,
                "{deletions} of {total} entries in the target would be deleted (limit: {max_percent} %)"
            ),
            Self::NotEnoughSpace {
                needed,
                reserve,
                available,
            } => write!(
                f,
                "not enough space in the target: {} needed plus {} reserve, {} available",
                human_bytes(*needed),
                human_bytes(*reserve),
                human_bytes(*available)
            ),
            Self::TargetMissing => {
                f.write_str("the target does not exist and would be created; is it mounted?")
            }
            Self::PermissionsNotSupported { fs_type } => {
                write!(
                    f,
                    "{fs_type} does not store permissions and owner; they are not compared"
                )
            }
            Self::XattrsNotSupported { fs_type } => write!(
                f,
                "{fs_type} does not store extended attributes and ACLs; they are not compared"
            ),
        }
    }
}

/// Space on the target. An estimate: metadata, compression and other writers are not
/// taken into account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SpaceCheck {
    /// Highest additional demand during the run. Usually more than `change`, because
    /// files are deleted only after copying.
    pub needed: u64,
    /// Difference after the run; negative if space becomes available.
    pub change: i64,
    /// Space that should remain available.
    pub reserve: u64,
    pub available: u64,
    pub sufficient: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub job_id: String,
    pub job_name: String,
    #[serde(serialize_with = "ser_path")]
    pub source: PathBuf,
    #[serde(serialize_with = "ser_path")]
    pub target: PathBuf,
    /// With `versioned`, deletions move entries to the version directory.
    pub delete_mode: DeleteMode,
    /// In order of execution; skipped entries and conflicts are at the end.
    pub items: Vec<PlanItem>,
    pub summary: PlanSummary,
    pub space: SpaceCheck,
    pub warnings: Vec<SafetyWarning>,
    /// Entries that could not be read while scanning. They are left alone.
    pub errors: Vec<String>,
}

impl Plan {
    /// No errors, no conflicts and no serious warnings.
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty()
            && self.summary.conflict.count == 0
            && !self.warnings.iter().any(SafetyWarning::is_serious)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error(transparent)]
    Filter(#[from] FilterError),
    #[error("source: {0}")]
    Source(#[source] ScanError),
    #[error("target: {0}")]
    Target(#[source] ScanError),
    #[error("target: {}: {source}", path.display())]
    TargetInfo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("compare.method \"hash\" is not implemented yet")]
    HashNotImplemented,
}

#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    /// Number of threads per scan; `None` = rayon default (number of CPUs).
    pub threads: Option<usize>,
}

/// Scans source and target of a job, compares them and creates the plan. Reads only.
pub fn plan_job(
    job_id: &str,
    job: &Job,
    opts: &PlanOptions,
    control: &ScanControl,
) -> Result<Plan, PlanError> {
    if job.compare.method == CompareMethod::Hash {
        return Err(PlanError::HashNotImplemented);
    }
    let src_filter = Filter::new(&job.filter)?;
    let dst_filter = target_filter(job)?;
    let src_opts = ScanOptions {
        one_filesystem: job.behaviour.one_filesystem,
        symlinks: job.behaviour.symlinks,
        threads: opts.threads,
        ..ScanOptions::default()
    };
    // Links on the target are never followed: what they point to is not part of it.
    let dst_opts = ScanOptions {
        symlinks: SymlinkMode::CopyLink,
        reserved: version_dir_in_target(job).into_iter().collect(),
        ..src_opts.clone()
    };
    let target_missing = match std::fs::symlink_metadata(&job.target) {
        Ok(_) => false,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(source) => {
            return Err(PlanError::TargetInfo {
                path: job.target.clone(),
                source,
            });
        }
    };

    // If one side fails, there is no point in finishing the other one.
    let scan_side = |root: &Path, filter: &Filter, opts: &ScanOptions| {
        let r = scan_with_control(root, filter, opts, control);
        if r.is_err() {
            control.cancel.store(true, Ordering::Relaxed);
        }
        r
    };
    let (src, dst) = std::thread::scope(|s| {
        let dst = s.spawn(|| {
            if target_missing {
                Ok(ScanResult::empty(&job.target))
            } else {
                scan_side(&job.target, &dst_filter, &dst_opts)
            }
        });
        let src = scan_side(&job.source, &src_filter, &src_opts);
        (src, dst.join().expect("scanning does not panic"))
    });
    let (src, dst) = match (src, dst) {
        (Ok(s), Ok(d)) => (s, d),
        // Report the cause, not the side that was cancelled because of it.
        (Err(ScanError::Cancelled) | Ok(_), Err(e)) => return Err(PlanError::Target(e)),
        (Err(e), _) => return Err(PlanError::Source(e)),
    };

    let info = TargetInfo::detect(&job.target).map_err(|source| PlanError::TargetInfo {
        path: job.target.clone(),
        source,
    })?;
    let mut plan = build_plan(job_id, job, &src, &dst, &info);
    if target_missing {
        plan.warnings.insert(0, SafetyWarning::TargetMissing);
    }
    Ok(plan)
}

/// Creates the plan from two scans. The target must have been scanned without size
/// limits and with `SymlinkMode::CopyLink`, as `plan_job` does.
pub fn build_plan(
    job_id: &str,
    job: &Job,
    src: &ScanResult,
    dst: &ScanResult,
    info: &TargetInfo,
) -> Plan {
    let comparison = compare(src, dst, &compare_options(job, info));
    let (items, equal) = Planner::new(job, info).run(&comparison);

    let mut summary = PlanSummary {
        equal,
        ..PlanSummary::default()
    };
    for item in &items {
        summary.add(item);
    }
    let space = check_space(&items, info);
    let mut warnings = Vec::new();
    if src.entries.is_empty() && job.safety.abort_if_source_empty {
        warnings.push(SafetyWarning::SourceEmpty);
    }
    let total = dst.entries.len() as u64;
    let max_percent = job.safety.max_delete_percent;
    if summary.deletions() * 100 > total * u64::from(max_percent) {
        warnings.push(SafetyWarning::ManyDeletions {
            deletions: summary.deletions(),
            total,
            max_percent,
        });
    }
    if !space.sufficient {
        warnings.push(SafetyWarning::NotEnoughSpace {
            needed: space.needed,
            reserve: space.reserve,
            available: space.available,
        });
    }
    let m = &job.metadata;
    if !info.unix_permissions && (m.mode || m.owner != OwnerMode::Never) {
        warnings.push(SafetyWarning::PermissionsNotSupported {
            fs_type: info.fs_type.clone(),
        });
    }
    if !info.xattrs && (m.xattr || m.acl) {
        warnings.push(SafetyWarning::XattrsNotSupported {
            fs_type: info.fs_type.clone(),
        });
    }
    Plan {
        job_id: job_id.to_owned(),
        job_name: job.name.clone(),
        source: job.source.clone(),
        target: job.target.clone(),
        delete_mode: job.delete.mode,
        items,
        summary,
        space,
        warnings,
        errors: src
            .errors
            .iter()
            .map(|e| format!("source: {e}"))
            .chain(dst.errors.iter().map(|e| format!("target: {e}")))
            .collect(),
    }
}

/// The filter for the target. Size limits are left out, because the size of a file on
/// the target says nothing about whether its counterpart in the source is included; the
/// comparison takes care of it.
fn target_filter(job: &Job) -> Result<Filter, FilterError> {
    if job.filter.delete_excluded_in_target {
        return Ok(Filter::all());
    }
    let mut f = job.filter.clone();
    f.size_min = None;
    f.size_max = None;
    Filter::new(&f)
}

/// The version directory relative to the target, if it is located there. It is never
/// touched, even if versioning is currently switched off.
fn version_dir_in_target(job: &Job) -> Option<PathBuf> {
    let v = &job.delete.version_dir;
    let rel = if v.is_absolute() {
        artsync_config::normalize(v)
            .strip_prefix(artsync_config::normalize(&job.target))
            .ok()?
            .to_owned()
    } else {
        artsync_config::normalize(v)
    };
    (!rel.as_os_str().is_empty()).then_some(rel)
}

fn compare_options(job: &Job, info: &TargetInfo) -> CompareOptions {
    let m = &job.metadata;
    CompareOptions {
        method: job.compare.method,
        mtime_tolerance_ms: job.compare.mtime_tolerance_ms,
        ignore_time_shift_hours: job.compare.ignore_time_shift_hours.clone(),
        dir_times: m.times,
        mode: m.mode && info.unix_permissions,
        owner: match m.owner {
            OwnerMode::Never => false,
            // Without the permission to change it, a different owner would be reported
            // on every run.
            OwnerMode::IfPossible => info.unix_permissions && can_chown(),
            OwnerMode::Always => true,
        },
        xattrs: XattrSelection {
            user: m.xattr && info.xattrs,
            acl: m.acl && info.xattrs,
        },
        case_insensitive: info.case_insensitive,
        symlinks: job.behaviour.symlinks,
        delete_excluded: job.filter.delete_excluded_in_target,
        size_min: job.filter.size_min,
        size_max: job.filter.size_max,
    }
}

/// Does this process have `CAP_CHOWN` (root usually has)?
fn can_chown() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let caps = s.lines().find_map(|l| l.strip_prefix("CapEff:"))?;
            u64::from_str_radix(caps.trim(), 16).ok()
        })
        .is_some_and(|caps| caps & 1 != 0)
}

/// The items of each step, in the order of execution.
#[derive(Default)]
struct Steps {
    renames: Vec<PlanItem>,
    /// Entries that have to make way for one of another type.
    blocking: Vec<PlanItem>,
    create_dirs: Vec<PlanItem>,
    files: Vec<PlanItem>,
    symlinks: Vec<PlanItem>,
    metadata: Vec<PlanItem>,
    delete_files: Vec<PlanItem>,
    delete_dirs: Vec<PlanItem>,
    /// Metadata and times of directories. Last, because every change to the contents
    /// alters the time, and because the final permissions may forbid such changes.
    dir_metadata: Vec<PlanItem>,
    /// Skipped entries and conflicts.
    not_executed: Vec<PlanItem>,
}

struct Planner<'j> {
    job: &'j Job,
    info: &'j TargetInfo,
    version_dir: Option<PathBuf>,
}

/// What the planner knows about an entry when it reaches its children.
#[derive(Clone, Copy, Default)]
struct State {
    /// Something in or below this target entry must stay.
    kept: bool,
    /// In conflict or below such an entry.
    blocked: bool,
    /// Removed at the beginning to make way for an entry of another type.
    makes_way: bool,
    /// Entries are created or removed directly in this directory.
    touched: bool,
}

impl<'j> Planner<'j> {
    fn new(job: &'j Job, info: &'j TargetInfo) -> Self {
        Self {
            job,
            info,
            version_dir: version_dir_in_target(job),
        }
    }

    /// Returns the ordered items and the number of equal entries.
    fn run(&self, comparison: &Comparison<'_>) -> (Vec<PlanItem>, u64) {
        let diffs = &comparison.items;
        let mut state = vec![State::default(); diffs.len()];
        self.mark_kept(diffs, &mut state);

        let mut steps = Steps::default();
        let mut equal = 0;
        for (i, d) in diffs.iter().enumerate() {
            if d.parent.is_some_and(|p| state[p].blocked) {
                state[i].blocked = true;
                steps
                    .not_executed
                    .push(item(d, Action::Skip(SkipReason::PartOfConflict)));
                continue;
            }
            match &d.hold {
                Some(Hold::Skip(reason)) => {
                    state[i].blocked = true;
                    steps.not_executed.push(item(d, Action::Skip(*reason)));
                    continue;
                }
                Some(Hold::Conflict(why)) => {
                    state[i].blocked = true;
                    steps
                        .not_executed
                        .push(item(d, Action::Conflict(why.clone())));
                    continue;
                }
                None => {}
            }
            if let Some(why) = self.conflict(d, state[i].kept) {
                state[i].blocked = true;
                steps.not_executed.push(item(d, Action::Conflict(why)));
                continue;
            }
            let touches_parent = match &d.diff {
                DiffKind::Equal => {
                    equal += 1;
                    false
                }
                DiffKind::OnlySource => {
                    self.create(d, &mut steps);
                    true
                }
                DiffKind::OnlyTarget => {
                    state[i].makes_way = d.parent.is_some_and(|p| state[p].makes_way);
                    self.delete(d, state[i], &mut steps)
                }
                DiffKind::TypeMismatch { .. } => {
                    state[i].makes_way = true;
                    self.delete(d, state[i], &mut steps);
                    self.create(d, &mut steps);
                    true
                }
                DiffKind::Differs(reasons) => self.update(d, *reasons, &mut steps),
            };
            if touches_parent && let Some(p) = d.parent {
                state[p].touched = true;
            }
        }
        for (d, state) in diffs.iter().zip(&state) {
            if !state.blocked {
                self.finish_dir(d, state.touched, &mut steps);
            }
        }
        // Children before their parents.
        steps.blocking.reverse();
        steps.delete_dirs.reverse();
        steps.dir_metadata.reverse();
        let items = [
            steps.renames,
            steps.blocking,
            steps.create_dirs,
            steps.files,
            steps.symlinks,
            steps.metadata,
            steps.delete_files,
            steps.delete_dirs,
            steps.dir_metadata,
            steps.not_executed,
        ]
        .concat();
        (items, equal)
    }

    /// Determines which target entries have to stay. A directory stays as soon as
    /// anything in it does.
    fn mark_kept(&self, diffs: &[DiffItem<'_>], state: &mut [State]) {
        for (i, d) in diffs.iter().enumerate().rev() {
            let removed = matches!(d.diff, DiffKind::OnlyTarget | DiffKind::TypeMismatch { .. });
            if !removed || d.dst.is_none() {
                continue;
            }
            state[i].kept |=
                d.hold.is_some() || d.dst_hidden || self.job.delete.mode == DeleteMode::Never;
            if state[i].kept
                && let Some(p) = d.parent
            {
                state[p].kept = true;
            }
        }
    }

    /// Reasons why an entry cannot be processed that only the plan can know.
    fn conflict(&self, d: &DiffItem<'_>, kept: bool) -> Option<String> {
        let src = d.src?;
        let creates = match &d.diff {
            DiffKind::OnlySource => true,
            DiffKind::TypeMismatch { .. } => {
                if self.job.delete.mode == DeleteMode::Never {
                    return Some(
                        "an entry of another type is in the way, but deleting is disabled".into(),
                    );
                }
                if kept {
                    return Some(
                        "a directory is in the way that contains entries to be kept".into(),
                    );
                }
                true
            }
            DiffKind::Differs(r) if r.intersects(DiffReasons::CONTENT) => false,
            _ => return None,
        };
        if creates {
            if self.version_dir.as_ref() == Some(&d.rel_path) {
                return Some("this name is reserved for the version directory".into());
            }
            if let Some(why) = d
                .rel_path
                .file_name()
                .and_then(|n| self.info.name_problem(n))
            {
                return Some(why);
            }
            if src.kind.is_symlink() && !self.info.symlinks {
                return Some(format!("{} does not support symlinks", self.info.fs_type));
            }
        }
        match self.info.max_file_size {
            Some(max) if src.size > max => Some(format!(
                "file is too large for {} (limit: {})",
                self.info.fs_type,
                human_bytes(max)
            )),
            _ => None,
        }
    }

    fn create(&self, d: &DiffItem<'_>, steps: &mut Steps) {
        let Some(src) = d.src else { return };
        match src.kind {
            Kind::Dir => steps.create_dirs.push(item(d, Action::CreateDir)),
            Kind::File => steps.files.push(PlanItem {
                bytes: src.size,
                ..item(d, Action::CopyNew)
            }),
            Kind::Symlink { .. } => steps.symlinks.push(item(d, Action::CopyNew)),
            // Put on hold by the comparison.
            Kind::Other => {}
        }
    }

    /// Returns whether the entry is actually removed.
    fn delete(&self, d: &DiffItem<'_>, state: State, steps: &mut Steps) -> bool {
        let Some(dst) = d.dst else { return false };
        let mut it = PlanItem {
            rel_path: d.target_path.clone().unwrap_or_else(|| d.rel_path.clone()),
            kind: dst.kind.clone(),
            ..item(d, Action::DeleteFile)
        };
        if state.kept {
            it.action = Action::Skip(if self.job.delete.mode == DeleteMode::Never {
                SkipReason::DeleteDisabled
            } else {
                SkipReason::NotEmpty
            });
            steps.not_executed.push(it);
            return false;
        }
        let is_dir = dst.kind.is_dir();
        if is_dir {
            it.action = Action::DeleteDir;
        } else {
            it.bytes = dst.size;
            if self.job.delete.mode == DeleteMode::Delete {
                it.frees = freed_by(dst);
            }
        }
        if state.makes_way {
            steps.blocking.push(it);
        } else if is_dir {
            steps.delete_dirs.push(it);
        } else {
            steps.delete_files.push(it);
        }
        true
    }

    /// Returns whether the parent directory is changed.
    fn update(&self, d: &DiffItem<'_>, reasons: DiffReasons, steps: &mut Steps) -> bool {
        let (Some(src), Some(dst)) = (d.src, d.dst) else {
            return false;
        };
        let renamed = reasons.contains(DiffReasons::NAME_CASE);
        if renamed {
            steps.renames.push(PlanItem {
                rename_from: d.target_path.clone(),
                ..item(d, Action::RenameCase)
            });
        }
        if src.kind.is_dir() {
            // Everything else is done in `finish_dir`.
            return renamed;
        }
        if reasons.intersects(DiffReasons::CONTENT) {
            let keeps_old = self.job.delete.mode == DeleteMode::Versioned
                && self.job.delete.version_overwritten;
            let it = PlanItem {
                bytes: src.size,
                frees: if keeps_old { 0 } else { freed_by(dst) },
                ..item(d, Action::Overwrite)
            };
            if src.kind.is_symlink() {
                steps.symlinks.push(it);
            } else {
                steps.files.push(it);
            }
            // The new version is written to a temporary file and renamed.
            return true;
        }
        if reasons.intersects(DiffReasons::METADATA) {
            steps.metadata.push(item(d, Action::UpdateMeta));
        }
        renamed
    }

    /// Metadata of a directory that exists in the source.
    fn finish_dir(&self, d: &DiffItem<'_>, touched: bool, steps: &mut Steps) {
        if !d.src.is_some_and(|s| s.kind.is_dir()) {
            return;
        }
        let (created, reasons) = match d.diff {
            DiffKind::Differs(r) => (false, r),
            DiffKind::Equal => (false, DiffReasons::empty()),
            _ => (true, DiffReasons::empty()),
        };
        if reasons.intersects(DiffReasons::METADATA) {
            steps.dir_metadata.push(item(d, Action::UpdateMeta));
        } else if self.job.metadata.times
            && (created || touched || reasons.contains(DiffReasons::MTIME))
        {
            steps.dir_metadata.push(item(d, Action::SetDirTimes));
        }
    }
}

fn item(d: &DiffItem<'_>, action: Action) -> PlanItem {
    PlanItem {
        rel_path: d.rel_path.clone(),
        rename_from: None,
        kind: d
            .src
            .or(d.dst)
            .map_or(Kind::Other, |entry| entry.kind.clone()),
        diff: d.diff.clone(),
        action,
        user_override: None,
        bytes: 0,
        frees: 0,
    }
}

/// Removing one of several hard links does not free anything.
fn freed_by(e: &Entry) -> u64 {
    if e.nlink > 1 { 0 } else { e.size }
}

/// Goes through the plan in order of execution and determines the highest demand.
fn check_space(items: &[PlanItem], info: &TargetInfo) -> SpaceCheck {
    const MAX_RESERVE: u64 = 1 << 30;
    let blocks = |bytes: u64| {
        let b = bytes
            .div_ceil(info.block_size)
            .saturating_mul(info.block_size);
        i64::try_from(b).unwrap_or(i64::MAX)
    };
    let (mut used, mut peak) = (0i64, 0i64);
    for item in items {
        match item.action {
            Action::CreateDir => used = used.saturating_add(blocks(1)),
            Action::CopyNew | Action::Overwrite => used = used.saturating_add(blocks(item.bytes)),
            _ => {}
        }
        // An overwritten file is only released after its replacement is complete.
        peak = peak.max(used);
        used = used.saturating_sub(blocks(item.frees));
    }
    let needed = peak.unsigned_abs();
    let reserve = (info.total / 100).min(MAX_RESERVE);
    SpaceCheck {
        needed,
        change: used,
        reserve,
        available: info.available,
        // A plan that needs no space can always be executed, e.g. to clean up.
        sufficient: needed == 0 || needed.saturating_add(reserve) <= info.available,
    }
}
