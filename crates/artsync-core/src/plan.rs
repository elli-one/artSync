//! Turns a comparison into an ordered list of actions (see
//! `doc/spec/04-vergleich-und-plan.md`). Nothing is executed here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use artsync_config::{CompareMethod, DeleteMode, Job, OwnerMode, SlowTarget, SymlinkMode};
use serde::{Deserialize, Serialize};

use crate::compare::{
    CompareOptions, Comparison, DiffItem, DiffKind, DiffReasons, Hold, SkipReason, XattrSelection,
    compare,
};
use crate::contents::{Sides, Unreadable, compare_contents};
use crate::entry::{Entry, Kind, Timestamp, ser_opt_path, ser_path};
use crate::filter::{Filter, FilterError};
use crate::format::human_bytes;
use crate::mounts::{Mounts, resolve};
use crate::saved::{self, Snapshot, TargetScan};
use crate::scan::{ScanControl, ScanError, ScanOptions, ScanResult, scan_with_control};
use crate::storage::{ScanSetup, ScanThreads, WriteMode};
use crate::target::TargetInfo;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    CreateDir,
    /// Copy a file or create a symlink.
    CopyNew,
    /// Copy the contents again (for symlinks: create the link again).
    Overwrite,
    /// Create another name for the file `link_to` (`behaviour.hardlinks`).
    HardLink,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// For `HardLink`: another name of the same file, which is in place by then.
    #[serde(
        serialize_with = "ser_opt_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub link_to: Option<PathBuf>,
    /// Type of the entry the action applies to.
    pub kind: Kind,
    pub diff: DiffKind,
    pub action: Action,
    /// Bytes to copy or, for deletions, the size of the deleted file.
    pub bytes: u64,
    /// Bytes that become available on the target through this item.
    pub frees: u64,
    /// For deletions at the beginning: the entry of another type that takes the place.
    #[serde(
        serialize_with = "ser_opt_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub makes_way_for: Option<PathBuf>,
    /// Size and time in the source and in the target, for display.
    #[serde(skip)]
    pub before_after: [Option<(u64, Timestamp)>; 2],
    /// The file in the target that loses this name.
    #[serde(skip)]
    pub(crate) removes: Option<Inode>,
}

/// A file in the target with several names. Its space is only released with the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Inode {
    id: (u64, u64),
    names: u64,
    size: u64,
}

impl PlanItem {
    fn releases(&mut self, e: &Entry) {
        if e.nlink > 1 {
            // Decided by `release_shared`.
            self.removes = Some(Inode {
                id: (e.dev, e.ino),
                names: e.nlink,
                size: e.size,
            });
        } else {
            self.frees = e.size;
        }
    }

    /// Is there an entry in the target that this item replaces?
    pub(crate) fn replaces_entry(&self) -> bool {
        self.action == Action::Overwrite
            || (self.action == Action::HardLink && matches!(self.diff, DiffKind::Differs(_)))
    }

    /// Replaces an entry in the target by one with other contents.
    pub fn overwrites(&self) -> bool {
        self.action == Action::Overwrite
            || (self.action == Action::HardLink
                && matches!(self.diff, DiffKind::Differs(r) if r.intersects(DiffReasons::CONTENT)))
    }

    /// Deletes something that is missing in the source (and does not merely make way).
    pub fn is_surplus_deletion(&self) -> bool {
        matches!(self.action, Action::DeleteFile | Action::DeleteDir)
            && self.makes_way_for.is_none()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSummary {
    pub create_dir: Count,
    pub copy_new: Count,
    pub overwrite: Count,
    pub hard_link: Count,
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
    pub(crate) fn add(&mut self, item: &PlanItem) {
        let c = match item.action {
            Action::CreateDir => &mut self.create_dir,
            Action::CopyNew => &mut self.copy_new,
            Action::Overwrite => &mut self.overwrite,
            Action::HardLink => &mut self.hard_link,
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
            self.hard_link,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyWarning {
    /// The source contains nothing, or nothing but directories although files would be
    /// deleted from the target.
    SourceEmpty,
    /// The path belongs to a device that is not mounted; what is there now is on another
    /// filesystem, usually the system disk.
    NotMounted {
        side: Side,
        #[serde(serialize_with = "ser_path")]
        path: PathBuf,
        /// Where the device should be mounted, or a directory above it.
        #[serde(serialize_with = "ser_path")]
        expected: PathBuf,
    },
    /// Nothing is mounted on a configured mount point within the source or target, and
    /// the plan deletes (or writes) entries below it.
    NestedNotMounted {
        side: Side,
        #[serde(serialize_with = "ser_path")]
        path: PathBuf,
    },
    /// The target is not on the device given in `target_device`.
    WrongDevice {
        expected: String,
        found: Option<String>,
    },
    /// Another device than in the last run.
    DeviceChanged {
        side: Side,
        before: String,
        now: Option<String>,
    },
    /// Not everything in the source can be read or copied. Nothing is deleted then: the
    /// missing entries might be the new location of what would be deleted.
    DeletionsPostponed {
        errors: u64,
        conflicts: u64,
    },
    /// `behaviour.hardlinks` is set, but the target cannot store them.
    HardLinksNotSupported {
        fs_type: String,
    },
    /// The job has commands, which only a run executes.
    HooksNotExecuted {
        /// When, and which.
        commands: Vec<(String, Vec<String>)>,
    },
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
        /// The space would suffice if surplus entries were deleted before copying.
        fits_if_deleted_first: bool,
    },
    /// Files with the same size and time have other contents: one of them may be damaged,
    /// or a program kept the time when changing it.
    SameTimeOtherContents {
        files: u64,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Source,
    Target,
}

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Source => "source",
            Self::Target => "target",
        })
    }
}

impl SafetyWarning {
    /// Would executing the plan be stopped or go wrong?
    pub fn is_serious(&self) -> bool {
        matches!(
            self,
            Self::SourceEmpty
                | Self::NotMounted { .. }
                | Self::NestedNotMounted { .. }
                | Self::WrongDevice { .. }
                | Self::DeviceChanged { .. }
                | Self::DeletionsPostponed { .. }
                | Self::ManyDeletions { .. }
                | Self::NotEnoughSpace { .. }
        )
    }
}

impl std::fmt::Display for SafetyWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceEmpty => f.write_str("the source is empty; is it mounted?"),
            Self::NotMounted {
                side,
                path,
                expected,
            } => write!(
                f,
                "the {side} is NOT MOUNTED: no device at {} (expected at or below {}); \
                 the path is on another filesystem instead, probably the system disk",
                path.display(),
                expected.display()
            ),
            Self::NestedNotMounted { side, path } => write!(
                f,
                "nothing is mounted at {} in the {side}, but entries below it would be changed",
                path.display()
            ),
            Self::WrongDevice { expected, found } => write!(
                f,
                "the target is on the wrong device: {} instead of uuid:{expected}",
                found.as_deref().unwrap_or("unknown")
            ),
            Self::DeviceChanged { side, before, now } => write!(
                f,
                "the {side} is on another device than in the last run: {} instead of {before}",
                now.as_deref().unwrap_or("unknown")
            ),
            Self::DeletionsPostponed { errors, conflicts } => write!(
                f,
                "nothing will be deleted, because not everything in the source can be copied \
                 ({errors} read errors, {conflicts} conflicts)"
            ),
            Self::HardLinksNotSupported { fs_type } => write!(
                f,
                "{fs_type} does not support hard links (or does not number its files); \
                 each one is copied as a separate file"
            ),
            Self::HooksNotExecuted { commands } => {
                f.write_str("commands of the job, which `plan` does not execute:")?;
                for (n, (when, c)) in commands.iter().enumerate() {
                    let sep = if n == 0 { "" } else { ";" };
                    write!(f, "{sep} {when}: {}", crate::hooks::list(c))?;
                }
                Ok(())
            }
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
                fits_if_deleted_first,
            } => write!(
                f,
                "not enough space in the target: {} needed plus {} reserve, {} available{}",
                human_bytes(*needed),
                human_bytes(*reserve),
                human_bytes(*available),
                if *fits_if_deleted_first {
                    "; it would fit if surplus files were deleted before copying (--delete-first)"
                } else {
                    ""
                }
            ),
            Self::SameTimeOtherContents { files } => write!(
                f,
                "other contents in spite of the same size and time: {files} {}; one side may be \
                 damaged. The run overwrites the copy in the target, so check the source first",
                if *files == 1 { "file" } else { "files" }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// How many of `errors` concern the source.
    pub source_errors: u64,
    /// Surplus entries are deleted before anything is copied.
    pub delete_first: bool,
    /// Devices of source and target, see [`Mounts::device_id`].
    pub source_device: Option<String>,
    pub target_device: Option<String>,
    /// Leftovers of interrupted runs in the target. They are removed by the next run and
    /// are not part of `items`.
    #[serde(skip)]
    pub temp_files: Vec<PathBuf>,
    #[serde(skip)]
    pub(crate) info: TargetInfo,
    /// How the directories were scanned.
    pub scan: Option<ScanSetup>,
    pub write_mode: WriteMode,
    /// Was the target scanned, or is its state after the last run used (fast mode)?
    pub target_scan: TargetScan,
    /// Entries in the target that something else changed since the last run. Only known
    /// after a complete scan in fast mode.
    #[serde(serialize_with = "ser_paths")]
    pub deviations: Vec<PathBuf>,
    /// The contents of the target on which the plan is based; only in fast mode.
    #[serde(skip)]
    pub(crate) contents: Option<Arc<Snapshot>>,
    /// The directories that were scanned; the executor refuses to work on others.
    #[serde(skip)]
    pub(crate) roots: Option<Roots>,
}

fn ser_paths<S: serde::Serializer>(p: &[PathBuf], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(p.iter().map(|p| p.to_string_lossy()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Roots {
    pub source: (u64, u64),
    /// `None` if the target did not exist.
    pub target: Option<(u64, u64)>,
    /// Filesystem of the target or, if it did not exist, of its closest existing parent.
    pub target_dev: u64,
}

/// A plan for another process, which shows it: with what the JSON of `artsync plan` does not
/// contain, but without what is needed to execute it. Names that are not valid UTF-8 are
/// changed.
#[derive(Serialize)]
struct SentPlan<'a> {
    plan: &'a Plan,
    items: Vec<SentItem>,
    block_size: u64,
    available: u64,
    total: u64,
}

#[derive(Deserialize)]
struct ReceivedPlan {
    plan: Plan,
    items: Vec<SentItem>,
    block_size: u64,
    available: u64,
    total: u64,
}

type SentItem = ([Option<(u64, Timestamp)>; 2], Option<Inode>);

impl Plan {
    /// For [`Self::receive`].
    pub fn send(&self) -> serde_json::Result<String> {
        serde_json::to_string(&SentPlan {
            plan: self,
            items: self
                .items
                .iter()
                .map(|i| (i.before_after, i.removes))
                .collect(),
            block_size: self.info.block_size,
            available: self.info.available,
            total: self.info.total,
        })
    }

    pub fn receive(json: &str) -> serde_json::Result<Self> {
        let r: ReceivedPlan = serde_json::from_str(json)?;
        let mut plan = r.plan;
        for (item, (before_after, removes)) in plan.items.iter_mut().zip(r.items) {
            item.before_after = before_after;
            item.removes = removes;
        }
        plan.info = TargetInfo {
            // Divided by.
            block_size: r.block_size.max(1),
            available: r.available,
            total: r.total,
            ..TargetInfo::default()
        };
        Ok(plan)
    }

    /// Surplus entries are kept in this run, because something in the source cannot be
    /// copied (see [`SafetyWarning::DeletionsPostponed`]).
    pub fn deletions_postponed(&self) -> bool {
        self.source_errors > 0 || self.summary.conflict.count > 0
    }

    /// May the user leave out this item? A changed spelling is not optional, because the
    /// paths of other items are based on it.
    pub fn can_leave_out(item: &PlanItem) -> bool {
        !matches!(
            item.action,
            Action::RenameCase | Action::SetDirTimes | Action::Skip(_) | Action::Conflict(_)
        )
    }

    /// All items that cannot be executed without the chosen ones, including these. Both
    /// slices have one element per item.
    pub fn dependents(&self, chosen: &[bool]) -> Vec<bool> {
        assert_eq!(chosen.len(), self.items.len());
        let mut out: Vec<bool> = self
            .items
            .iter()
            .zip(chosen)
            .map(|(i, c)| *c && Self::can_leave_out(i))
            .collect();
        if !out.contains(&true) {
            return out;
        }
        // One item may be the reason for another one, which is the reason for a third.
        loop {
            // Nothing in these directories is changed.
            let mut whole: HashSet<&Path> = HashSet::new();
            // Something in these directories is not deleted.
            let mut not_empty: HashSet<&Path> = HashSet::new();
            // Entries that are not put in place, so nothing has to make way for them.
            let mut missing: HashSet<&Path> = HashSet::new();
            for (n, item) in self.items.iter().enumerate().filter(|(n, _)| out[*n]) {
                let rel = item.rel_path.as_path();
                match (&item.action, &item.makes_way_for) {
                    (Action::DeleteFile | Action::DeleteDir, Some(way)) => {
                        missing.insert(way);
                    }
                    (Action::DeleteFile | Action::DeleteDir, None) => {
                        not_empty.extend(rel.ancestors().skip(1));
                        // Whoever wants to keep a directory wants to keep what is in it.
                        if chosen[n] && item.action == Action::DeleteDir {
                            whole.insert(rel);
                        }
                    }
                    (Action::CreateDir, _) => {
                        whole.insert(rel);
                        missing.insert(rel);
                    }
                    (Action::CopyNew | Action::Overwrite | Action::HardLink, _) => {
                        missing.insert(rel);
                    }
                    _ => {}
                }
            }
            let depends = |item: &PlanItem| {
                let rel = item.rel_path.as_path();
                let entry = match item.action {
                    Action::RenameCase | Action::Skip(_) | Action::Conflict(_) => return false,
                    Action::DeleteFile | Action::DeleteDir => item.makes_way_for.as_deref(),
                    _ => Some(rel),
                };
                entry.is_some_and(|e| missing.contains(e))
                    || item.link_to.as_deref().is_some_and(|l| missing.contains(l))
                    || (item.action == Action::DeleteDir && not_empty.contains(rel))
                    || (!whole.is_empty() && rel.ancestors().any(|a| whole.contains(a)))
            };
            let more: Vec<usize> = (0..out.len())
                .filter(|&n| !out[n] && depends(&self.items[n]))
                .collect();
            if more.is_empty() {
                return out;
            }
            for n in more {
                out[n] = true;
            }
        }
    }

    /// Leaves out the chosen items and everything that depends on them, for this run only.
    pub fn leave_out(&mut self, chosen: &[bool]) {
        let mask = self.dependents(chosen);
        if !mask.contains(&true) {
            return;
        }
        let mut left_out = Vec::new();
        let mut rest = Vec::with_capacity(self.items.len());
        for (mut item, out) in std::mem::take(&mut self.items).into_iter().zip(mask) {
            if out {
                // The directory itself has an item of its own if it is left out.
                if item.action == Action::SetDirTimes {
                    continue;
                }
                item.action = Action::Skip(SkipReason::LeftOut);
                item.bytes = 0;
                item.frees = 0;
                item.removes = None;
                left_out.push(item);
            } else {
                rest.push(item);
            }
        }
        release_shared(&mut rest);
        rest.extend(left_out);
        self.items = rest;

        let mut summary = PlanSummary {
            equal: self.summary.equal,
            ..PlanSummary::default()
        };
        for item in &self.items {
            summary.add(item);
        }
        self.summary = summary;
        let deletions = self.summary.deletions();
        self.warnings.retain_mut(|w| match w {
            SafetyWarning::ManyDeletions {
                deletions: d,
                total,
                max_percent,
            } => {
                *d = deletions;
                deletions * 100 > *total * u64::from(*max_percent)
            }
            SafetyWarning::SameTimeOtherContents { .. } => false,
            SafetyWarning::DeletionsPostponed { .. } => {
                self.items.iter().any(PlanItem::is_surplus_deletion)
            }
            _ => true,
        });
        self.warnings.extend(suspicious(&self.items));
        // Without what was to be replaced or deleted, less space is released.
        self.update_space();
    }

    fn update_space(&mut self) {
        self.space = check_space(&self.items, &self.info);
        self.warnings
            .retain(|w| !matches!(w, SafetyWarning::NotEnoughSpace { .. }));
        self.warnings.extend(space_warning(
            &self.items,
            self.space,
            &self.info,
            self.delete_first,
        ));
    }

    /// Deletes surplus entries before anything is copied. Changes the order of the items.
    pub fn put_deletions_first(&mut self) {
        if !self.delete_first {
            self.items = deletions_first(std::mem::take(&mut self.items));
            self.delete_first = true;
            self.update_space();
        }
    }

    /// Takes into account that the available space has changed since the comparison.
    pub fn set_available(&mut self, bytes: u64) {
        if self.info.available != bytes {
            self.info.available = bytes;
            self.update_space();
        }
    }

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
    #[error("source and target overlap: {} and {} (after resolving links and mounts)", src.display(), dst.display())]
    Overlap { src: PathBuf, dst: PathBuf },
    #[error("comparing the contents: {0}")]
    Contents(#[source] std::io::Error),
}

#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    /// Number of threads per scan; `None` = as suits the storage.
    pub threads: Option<usize>,
    /// Delete surplus entries before copying, if there is not enough space otherwise.
    pub delete_first: bool,
    /// Devices used in the last run of the job, if known.
    pub last_source_device: Option<String>,
    pub last_target_device: Option<String>,
    /// Where the state of the target is kept for `behaviour.fast_mode` (see
    /// [`crate::saved::file_name`]).
    pub saved_target: Option<PathBuf>,
    /// Scan the target even in fast mode.
    pub full_scan: bool,
    /// Compare the contents of all files, whatever the job says.
    pub contents: bool,
}

/// Device and inode of a directory.
pub(crate) fn dir_id(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map(|m| (m.dev(), m.ino()))
}

/// Does one of the directories contain the other one? Compares the directories themselves,
/// not their names, so links and bind mounts do not hide anything.
fn overlap(source: &Path, target: &Path) -> bool {
    let contains = |outer: &Path, inner: &Path| {
        let Ok(id) = dir_id(outer) else { return false };
        // Below a symlink, `ancestors` has to follow the real path.
        resolve(inner).is_ok_and(|p| p.ancestors().any(|a| dir_id(a).is_ok_and(|i| i == id)))
    };
    contains(source, target) || contains(target, source)
}

/// Scans source and target of a job, compares them and creates the plan. Reads only.
pub fn plan_job(
    job_id: &str,
    job: &Job,
    opts: &PlanOptions,
    control: &ScanControl,
) -> Result<Plan, PlanError> {
    let mut changed: Job;
    let job = if opts.contents {
        changed = job.clone();
        changed.compare.method = CompareMethod::Hash;
        &changed
    } else {
        job
    };
    if overlap(&job.source, &job.target) {
        return Err(PlanError::Overlap {
            src: job.source.clone(),
            dst: job.target.clone(),
        });
    }
    let target_info_error = |source| PlanError::TargetInfo {
        path: job.target.clone(),
        source,
    };
    let source_error = |source| {
        PlanError::Source(ScanError::Io {
            path: job.source.clone(),
            source,
        })
    };
    // Determined before the scan: if something else is mounted meanwhile, the executor
    // notices the difference.
    let source_id = dir_id(&job.source).map_err(source_error)?;
    let existing = crate::target::closest_existing(&job.target).map_err(target_info_error)?;
    let target_dev = dir_id(&existing).map_err(target_info_error)?.0;

    let mounts = Mounts::read();
    let source = resolve(&job.source).map_err(source_error)?;
    let choose = |path: &Path| ScanThreads::choose(path, &mounts, opts.threads);
    let (src_threads, dst_threads) = (choose(&source), choose(&existing));
    let setup = ScanSetup {
        one_after_the_other: src_threads.compete(&dst_threads),
        source: src_threads,
        target: dst_threads,
    };

    let src_filter = Filter::new(&job.filter)?;
    let dst_filter = target_filter(job)?;
    let src_opts = ScanOptions {
        one_filesystem: job.behaviour.one_filesystem,
        symlinks: job.behaviour.symlinks,
        threads: setup.source.option(),
        ..ScanOptions::default()
    };
    // Links on the target are never followed: what they point to is not part of it.
    let dst_opts = ScanOptions {
        symlinks: SymlinkMode::CopyLink,
        threads: setup.target.option(),
        reserved: version_dir_in_target(job).into_iter().collect(),
        ..src_opts.clone()
    };
    // A link that leads nowhere counts as missing, too.
    let target_missing = match std::fs::metadata(&job.target) {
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
    let scan_source = || scan_side(&job.source, &src_filter, &src_opts);
    let target_info = || {
        TargetInfo::detect(&job.target).map_err(|source| PlanError::TargetInfo {
            path: job.target.clone(),
            source,
        })
    };
    let mut saved = match &opts.saved_target {
        Some(file) if job.behaviour.fast_mode => {
            let target = resolve(&job.target).map_err(target_info_error)?;
            let device = mounts.device_id(&existing);
            saved::load(file, job, &target, device.as_deref(), opts.full_scan)
        }
        _ => saved::Loaded::default(),
    };
    if let (Some(s), None) = (&saved.snapshot, &saved.full) {
        saved.full = s.probe(job, &target_info()?).err();
    }
    let use_saved = saved.snapshot.is_some() && saved.full.is_none();
    let scan_target = || {
        if target_missing {
            Ok(ScanResult::empty(&job.target))
        } else {
            scan_side(&job.target, &dst_filter, &dst_opts)
        }
    };
    let (src, dst) = if use_saved {
        (scan_source(), Ok(None))
    } else if setup.one_after_the_other {
        (scan_source(), scan_target().map(Some))
    } else {
        std::thread::scope(|s| {
            let dst = s.spawn(scan_target);
            (
                scan_source(),
                dst.join().expect("scanning does not panic").map(Some),
            )
        })
    };
    let (src, dst) = match (src, dst) {
        (Ok(s), Ok(d)) => (s, d),
        // Report the cause, not the side that was cancelled because of it.
        (Err(ScanError::Cancelled) | Ok(_), Err(e)) => return Err(PlanError::Target(e)),
        (Err(e), _) => return Err(PlanError::Source(e)),
    };

    let info = target_info()?;
    let write_mode = WriteMode::choose(job.behaviour.slow_target, &existing, &mounts);
    let build = |dst: &ScanResult| {
        let mode = write_mode.clone();
        let how = How {
            delete_first: opts.delete_first,
            contents: Some((&setup, control)),
        };
        build_plan_in_order(job_id, job, &src, dst, &info, how, mode)
    };
    // Without a scan, the plan is based on the saved state, if that proves to be right.
    let mut fast_plan = None;
    if let (None, Some(s)) = (&dst, &saved.snapshot) {
        let p = build(&s.scan)?;
        match saved::verify(&p, s, job, &info, setup.target.option()) {
            Ok(()) => fast_plan = Some(p),
            Err(why) => saved.full = Some(why),
        }
    }
    let mut plan = match (fast_plan, saved.snapshot) {
        (Some(mut p), Some(s)) => {
            p.target_scan = s.origin(job);
            p.contents = Some(Arc::new(s));
            p
        }
        (_, before) => {
            let dst = match dst {
                Some(d) => d,
                None => scan_target().map_err(PlanError::Target)?,
            };
            let mut p = build(&dst)?;
            if let Some(why) = saved.full {
                p.target_scan = TargetScan::FullBecause(why);
                if let Some(s) = before {
                    p.deviations = s.deviations(&dst, job, &info);
                }
                p.contents = Some(Arc::new(Snapshot::of_scan(dst)));
            }
            p
        }
    };
    if target_missing {
        plan.warnings.insert(0, SafetyWarning::TargetMissing);
    }
    plan.scan = Some(setup.clone());
    // Again: something may have been unmounted during the scan.
    let mounts = Mounts::read();
    let target = resolve(&job.target).map_err(target_info_error)?;
    plan.source_device = mounts.device_id(&source);
    plan.target_device = mounts.device_id(&existing);
    let found = check_devices(job, opts, &mounts, &source, &target, &plan);
    plan.warnings.splice(0..0, found);
    plan.roots = Some(Roots {
        source: source_id,
        target: if target_missing {
            None
        } else {
            Some(dir_id(&job.target).map_err(target_info_error)?)
        },
        target_dev,
    });
    Ok(plan)
}

/// Are the right filesystems mounted? `source` and `target` are resolved paths.
fn check_devices(
    job: &Job,
    opts: &PlanOptions,
    mounts: &Mounts,
    source: &Path,
    target: &Path,
    plan: &Plan,
) -> Vec<SafetyWarning> {
    let mut out = Vec::new();
    // A device named in the job is more reliable than any guess.
    let mut target_confirmed = false;
    if let Some(d) = &job.target_device {
        let expected = d.fs_uuid.trim();
        target_confirmed = plan
            .target_device
            .as_deref()
            .and_then(|d| d.strip_prefix("uuid:"))
            .is_some_and(|u| u.eq_ignore_ascii_case(expected));
        if !target_confirmed {
            out.push(SafetyWarning::WrongDevice {
                expected: expected.to_owned(),
                found: plan.target_device.clone(),
            });
        }
    }
    for (side, path, given) in [
        (Side::Source, source, &job.source),
        (Side::Target, target, &job.target),
    ] {
        if side == Side::Target && target_confirmed {
            continue;
        }
        if let Some(expected) = mounts.missing_mount(path) {
            out.push(SafetyWarning::NotMounted {
                side,
                path: given.clone(),
                expected,
            });
        }
    }
    for (side, last, now) in [
        (Side::Source, &opts.last_source_device, &plan.source_device),
        (Side::Target, &opts.last_target_device, &plan.target_device),
    ] {
        if let Some(before) = last
            && now.as_ref() != Some(before)
            && !(side == Side::Target && target_confirmed)
        {
            out.push(SafetyWarning::DeviceChanged {
                side,
                before: before.clone(),
                now: now.clone(),
            });
        }
    }
    let changes = |rel: &Path, only_deletions: bool| {
        plan.items.iter().any(|i| {
            i.rel_path != rel
                && i.rel_path.starts_with(rel)
                && match i.action {
                    Action::DeleteFile | Action::DeleteDir => true,
                    Action::Skip(_) | Action::Conflict(_) => false,
                    _ => !only_deletions,
                }
        })
    };
    for (side, root) in [(Side::Source, source), (Side::Target, target)] {
        for rel in mounts.missing_below(root) {
            if changes(&rel, side == Side::Source) {
                out.push(SafetyWarning::NestedNotMounted {
                    side,
                    path: root.join(rel),
                });
            }
        }
    }
    out
}

/// Creates the plan from two scans. The target must have been scanned without size
/// limits and with `SymlinkMode::CopyLink`, as `plan_job` does. The contents of files are
/// not compared.
pub fn build_plan(
    job_id: &str,
    job: &Job,
    src: &ScanResult,
    dst: &ScanResult,
    info: &TargetInfo,
) -> Plan {
    let mode = WriteMode::specified(job.behaviour.slow_target);
    let how = How {
        delete_first: false,
        contents: None,
    };
    build_plan_in_order(job_id, job, src, dst, info, how, mode)
        .expect("only comparing the contents can fail")
}

struct How<'a> {
    delete_first: bool,
    /// Needed to compare the contents, if the job requires it.
    contents: Option<(&'a ScanSetup, &'a ScanControl)>,
}

fn build_plan_in_order(
    job_id: &str,
    job: &Job,
    src: &ScanResult,
    dst: &ScanResult,
    info: &TargetInfo,
    how: How<'_>,
    write_mode: WriteMode,
) -> Result<Plan, PlanError> {
    let delete_first = how.delete_first;
    let mut comparison = compare(src, dst, &compare_options(job, info));
    let mut unreadable = Unreadable::default();
    if job.compare.method == CompareMethod::Hash
        && let Some((setup, control)) = how.contents
    {
        let sides = Sides {
            source: &job.source,
            target: &job.target,
            follow: job.behaviour.symlinks == SymlinkMode::Follow,
            times: job.metadata.times,
        };
        unreadable = compare_contents(&mut comparison.items, &sides, setup, control)
            .map_err(PlanError::Contents)?
            .ok_or(PlanError::Source(ScanError::Cancelled))?;
    }
    let (mut items, equal) = Planner::new(job, info).run(&comparison);
    if write_mode.mode == SlowTarget::Smr {
        new_files_first(&mut items);
    }
    if delete_first {
        items = deletions_first(items);
    }
    release_shared(&mut items);

    let mut summary = PlanSummary {
        equal,
        ..PlanSummary::default()
    };
    for item in &items {
        summary.add(item);
    }
    let space = check_space(&items, info);
    let mut warnings = Vec::new();
    // Mount points usually contain nothing or, for several shares, only empty directories.
    let no_files = src.entries.iter().all(|e| e.kind.is_dir());
    if (src.entries.is_empty() && job.safety.abort_if_source_empty)
        || (no_files && summary.deletions() > 0)
    {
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
    warnings.extend(space_warning(&items, space, info, delete_first));
    warnings.extend(suspicious(&items));
    let source_errors = (src.errors.len() + unreadable.source.len()) as u64;
    let conflicts = summary.conflict.count;
    if source_errors + conflicts > 0 && items.iter().any(PlanItem::is_surplus_deletion) {
        warnings.push(SafetyWarning::DeletionsPostponed {
            errors: source_errors,
            conflicts,
        });
    }
    if job.behaviour.hardlinks && !info.hard_links {
        warnings.push(SafetyWarning::HardLinksNotSupported {
            fs_type: info.fs_type.clone(),
        });
    }
    if !job.hooks.is_empty() {
        warnings.push(SafetyWarning::HooksNotExecuted {
            commands: job
                .hooks
                .all()
                .iter()
                .filter(|(_, c)| !c.is_empty())
                .map(|(when, c)| ((*when).to_owned(), c.to_vec()))
                .collect(),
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
    Ok(Plan {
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
            .chain(unreadable.source)
            .chain(dst.errors.iter().map(|e| format!("target: {e}")))
            .chain(unreadable.target)
            .collect(),
        source_errors,
        delete_first,
        source_device: None,
        target_device: None,
        temp_files: dst.temp_files.clone(),
        info: info.clone(),
        scan: None,
        write_mode,
        target_scan: TargetScan::Full,
        deviations: Vec::new(),
        contents: None,
        roots: None,
    })
}

/// Normally, changed contents come with another time.
fn suspicious(items: &[PlanItem]) -> Option<SafetyWarning> {
    let is_suspicious = |i: &&PlanItem| {
        i.overwrites()
            && matches!(i.diff, DiffKind::Differs(r)
                if r.contains(DiffReasons::CONTENTS) && !r.contains(DiffReasons::MTIME))
    };
    let files = items.iter().filter(is_suspicious).count() as u64;
    (files > 0).then_some(SafetyWarning::SameTimeOtherContents { files })
}

fn space_warning(
    items: &[PlanItem],
    space: SpaceCheck,
    info: &TargetInfo,
    delete_first: bool,
) -> Option<SafetyWarning> {
    (!space.sufficient).then(|| SafetyWarning::NotEnoughSpace {
        needed: space.needed,
        reserve: space.reserve,
        available: space.available,
        fits_if_deleted_first: !delete_first
            && check_space(&deletions_first(items.to_vec()), info).sufficient,
    })
}

/// Overwriting is the most expensive thing for a disk with SMR; it comes after what fits
/// into the buffer.
fn new_files_first(items: &mut [PlanItem]) {
    let is_file = |i: &PlanItem| {
        i.kind == Kind::File && matches!(i.action, Action::CopyNew | Action::Overwrite)
    };
    for group in items.chunk_by_mut(|a, b| is_file(a) && is_file(b)) {
        // Keeps the order otherwise.
        group.sort_by_key(|i| i.action == Action::Overwrite);
    }
}

/// Moves the deletion of surplus entries before everything that needs space. Renames stay
/// in front, because the paths of all other items are based on them.
fn deletions_first(items: Vec<PlanItem>) -> Vec<PlanItem> {
    let (mut out, rest): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|i| i.action == Action::RenameCase);
    let (deletions, rest): (Vec<_>, Vec<_>) =
        rest.into_iter().partition(PlanItem::is_surplus_deletion);
    out.extend(deletions);
    out.extend(rest);
    release_shared(&mut out);
    out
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
pub(crate) fn version_dir_in_target(job: &Job) -> Option<PathBuf> {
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
    /// After the files they refer to.
    hard_links: Vec<PlanItem>,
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
    /// Removed at the beginning to make way for this item, which has another type.
    makes_way: Option<usize>,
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
        let shared = self.shared_files(diffs);
        let mut linked: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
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
            if let Some(id) = d
                .src
                .map(|s| (s.dev, s.ino))
                .filter(|id| shared.contains(id))
            {
                if let DiffKind::TypeMismatch { .. } = &d.diff {
                    state[i].makes_way = Some(i);
                    self.delete(d, state[i].kept, Some(&d.rel_path), &mut steps);
                }
                // Decided when all names are known.
                linked.entry(id).or_default().push(i);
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
                    state[i].makes_way = d.parent.and_then(|p| state[p].makes_way);
                    let way_for = state[i].makes_way.map(|m| diffs[m].rel_path.as_path());
                    self.delete(d, state[i].kept, way_for, &mut steps)
                }
                DiffKind::TypeMismatch { .. } => {
                    state[i].makes_way = Some(i);
                    self.delete(d, state[i].kept, Some(&d.rel_path), &mut steps);
                    self.create(d, &mut steps);
                    true
                }
                DiffKind::Differs(reasons) => self.update(d, *reasons, &mut steps),
            };
            if touches_parent && let Some(p) = d.parent {
                state[p].touched = true;
            }
        }
        // In a fixed order, so the same situation always leads to the same plan.
        let mut linked: Vec<_> = linked.into_values().collect();
        linked.sort_unstable();
        for names in &linked {
            self.link(diffs, names, &mut state, &mut steps, &mut equal);
        }
        if !linked.is_empty() {
            // Keep the files of a directory together.
            for step in [&mut steps.files, &mut steps.hard_links] {
                step.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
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
            steps.hard_links,
            steps.delete_files,
            steps.delete_dirs,
            steps.dir_metadata,
            steps.not_executed,
        ]
        .concat();
        (items, equal)
    }

    /// The files in the source with several names that are to be linked in the target, too.
    fn shared_files(&self, diffs: &[DiffItem<'_>]) -> HashSet<(u64, u64)> {
        if !self.job.behaviour.hardlinks || !self.info.hard_links {
            return HashSet::new();
        }
        let mut seen = HashSet::new();
        let files = diffs.iter().filter_map(|d| d.src);
        files
            .filter(|s| s.kind == Kind::File && s.nlink > 1)
            .map(|s| (s.dev, s.ino))
            .filter(|id| !seen.insert(*id))
            .collect()
    }

    /// Plans the names of one file in the source: one of them is brought up to date like
    /// any other file, the others become links to it.
    fn link(
        &self,
        diffs: &[DiffItem<'_>],
        names: &[usize],
        state: &mut [State],
        steps: &mut Steps,
        equal: &mut u64,
    ) {
        let reasons = |i: usize| match diffs[i].diff {
            DiffKind::Equal => Some(DiffReasons::empty()),
            DiffKind::Differs(r) if !r.intersects(DiffReasons::CONTENT) => Some(r),
            _ => None,
        };
        let inode = |i: usize| diffs[i].dst.map(|d| (d.dev, d.ino));
        // How many of the names already belong to this file in the target?
        let mut used: HashMap<(u64, u64), u64> = HashMap::new();
        for &i in names {
            if reasons(i).is_some()
                && let Some(id) = inode(i)
            {
                *used.entry(id).or_default() += 1;
            }
        }
        // The file that needs the fewest changes.
        let best = names
            .iter()
            .copied()
            .filter_map(|i| {
                let n = used.get(&inode(i)?)?;
                let changes = reasons(i)?.intersects(DiffReasons::METADATA);
                Some((std::cmp::Reverse(*n), changes, i))
            })
            .min();
        let first = best.map_or(names[0], |(_, _, i)| i);
        // Set if the target already contains the right file.
        let mut kept = best.and(inode(first));
        if reasons(first).is_some_and(|r| r.intersects(DiffReasons::METADATA))
            && diffs[first].dst.map(|d| d.nlink) != kept.and_then(|id| used.get(&id).copied())
        {
            // It has more names, which must not change; `update` replaces it.
            kept = None;
        }
        for &i in names {
            let d = &diffs[i];
            let changed = if i == first {
                match d.diff {
                    DiffKind::Equal => {
                        *equal += 1;
                        false
                    }
                    DiffKind::Differs(r) => self.update_file(d, r, kept.is_some(), steps),
                    _ => {
                        self.create(d, steps);
                        true
                    }
                }
            } else {
                let mut renamed = false;
                if let DiffKind::Differs(r) = d.diff {
                    renamed = self.rename(d, r, steps);
                }
                if kept.is_some() && reasons(i).is_some() && inode(i) == kept {
                    *equal += u64::from(!renamed);
                    renamed
                } else {
                    let mut it = item(d, Action::HardLink);
                    it.link_to = Some(diffs[first].rel_path.clone());
                    match d.diff {
                        DiffKind::Equal => it.diff = DiffKind::Differs(DiffReasons::HARD_LINK),
                        DiffKind::Differs(r) => {
                            it.diff = DiffKind::Differs(r | DiffReasons::HARD_LINK);
                        }
                        _ => {}
                    }
                    if matches!(it.diff, DiffKind::Differs(_)) {
                        self.replaces(d, &mut it);
                    }
                    steps.hard_links.push(it);
                    true
                }
            };
            if changed && let Some(p) = d.parent {
                state[p].touched = true;
            }
        }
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
    fn delete(
        &self,
        d: &DiffItem<'_>,
        kept: bool,
        makes_way_for: Option<&Path>,
        steps: &mut Steps,
    ) -> bool {
        let Some(dst) = d.dst else { return false };
        let mut it = PlanItem {
            rel_path: d.target_path.clone().unwrap_or_else(|| d.rel_path.clone()),
            kind: dst.kind.clone(),
            makes_way_for: makes_way_for.map(Path::to_owned),
            ..item(d, Action::DeleteFile)
        };
        if kept {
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
                it.releases(dst);
            }
        }
        if makes_way_for.is_some() {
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
        if d.src.is_some_and(|s| s.kind.is_dir()) {
            // Everything else is done in `finish_dir`.
            return self.rename(d, reasons, steps);
        }
        // Permissions and owner belong to the file, not to the name: they would change for
        // all other names, too, wherever they are.
        let only_name = d.dst.is_some_and(|e| e.kind != Kind::File || e.nlink <= 1);
        self.update_file(d, reasons, only_name, steps)
    }

    fn rename(&self, d: &DiffItem<'_>, reasons: DiffReasons, steps: &mut Steps) -> bool {
        let renamed = reasons.contains(DiffReasons::NAME_CASE);
        if renamed {
            steps.renames.push(PlanItem {
                rename_from: d.target_path.clone(),
                ..item(d, Action::RenameCase)
            });
        }
        renamed
    }

    /// The entry in the target loses its contents (or at least this name).
    fn replaces(&self, d: &DiffItem<'_>, it: &mut PlanItem) {
        let keeps_old =
            self.job.delete.mode == DeleteMode::Versioned && self.job.delete.version_overwritten;
        if !keeps_old && let Some(dst) = d.dst {
            it.releases(dst);
        }
    }

    /// `in_place`: the metadata of the existing file may be changed. Otherwise, the file is
    /// replaced.
    fn update_file(
        &self,
        d: &DiffItem<'_>,
        reasons: DiffReasons,
        in_place: bool,
        steps: &mut Steps,
    ) -> bool {
        let Some(src) = d.src else { return false };
        let renamed = self.rename(d, reasons, steps);
        if reasons.intersects(DiffReasons::CONTENT)
            || (reasons.intersects(DiffReasons::METADATA) && !in_place)
        {
            let mut it = PlanItem {
                bytes: src.size,
                ..item(d, Action::Overwrite)
            };
            self.replaces(d, &mut it);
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
        link_to: None,
        kind: d
            .src
            .or(d.dst)
            .map_or(Kind::Other, |entry| entry.kind.clone()),
        diff: d.diff.clone(),
        action,
        bytes: 0,
        frees: 0,
        makes_way_for: None,
        before_after: [d.src, d.dst].map(|e| e.map(|e| (e.size, e.mtime))),
        removes: None,
    }
}

/// Removing one of several names of a file does not free anything, except for the last one.
fn release_shared(items: &mut [PlanItem]) {
    let mut removed: HashMap<(u64, u64), u64> = HashMap::new();
    for item in items {
        if let Some(inode) = item.removes {
            let n = removed.entry(inode.id).or_default();
            *n += 1;
            item.frees = if *n == inode.names { inode.size } else { 0 };
        }
    }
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
