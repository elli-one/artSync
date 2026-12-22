//! Comparison of two scans (see `doc/spec/04-vergleich-und-plan.md`).
//!
//! Both scans are sorted component-wise, so the entries of a directory follow it
//! directly. The merge join walks both lists directory by directory; within a pair of
//! directories the names are joined linearly. Joining per directory instead of over the
//! complete list makes it possible to pair directories that differ only in the case of
//! their name and still compare their contents.
//!
//! A mirror deletes what is missing in the source. "Missing" must therefore not be
//! confused with "not looked at": entries that a filter left out, directories that could
//! not be read and mount points that were not entered are kept, see [`SkipReason`].

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use artsync_config::{CompareMethod, SymlinkMode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::entry::{Entry, Kind, Timestamp};
use crate::scan::{ExcludeReason, ScanError, ScanResult};
pub use crate::xattr::XattrSelection;

bitflags::bitflags! {
    /// What differs between two entries of the same type.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct DiffReasons: u16 {
        const SIZE = 1 << 0;
        const MTIME = 1 << 1;
        /// Same size, but other contents (`compare.method = "hash"`).
        const CONTENTS = 1 << 2;
        const MODE = 1 << 3;
        const OWNER = 1 << 4;
        const XATTR = 1 << 5;
        const LINK_TARGET = 1 << 6;
        /// The names differ only in upper/lower case.
        const NAME_CASE = 1 << 7;
        /// Not connected with the other names of the file, as it is in the source.
        const HARD_LINK = 1 << 8;
        /// The contents were compared and are the same, only the time differs.
        const TIME = 1 << 9;
    }
}

impl DiffReasons {
    /// Differences that require copying the contents again (for directories, `MTIME`
    /// only means setting the time).
    pub const CONTENT: Self = Self::SIZE
        .union(Self::MTIME)
        .union(Self::CONTENTS)
        .union(Self::LINK_TARGET);
    pub const METADATA: Self = Self::MODE
        .union(Self::OWNER)
        .union(Self::XATTR)
        .union(Self::TIME);

    /// Lower-case names of all set flags, e.g. `["size", "mtime"]`.
    pub fn names(self) -> Vec<String> {
        self.iter_names()
            .map(|(n, _)| n.to_ascii_lowercase())
            .collect()
    }
}

impl Serialize for DiffReasons {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.names())
    }
}

impl<'de> Deserialize<'de> for DiffReasons {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let names: Vec<String> = Vec::deserialize(d)?;
        let flags = names
            .iter()
            .filter_map(|n| Self::from_name(&n.to_ascii_uppercase()));
        Ok(flags.collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    OnlySource,
    OnlyTarget,
    Differs(DiffReasons),
    TypeMismatch { src: Kind, dst: Kind },
    Equal,
}

/// Why nothing is done for an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// FIFO, socket or device file in the source.
    SpecialFile,
    /// Left out by filters or options; stays on the target.
    Excluded,
    /// The source could not be read here, so the entry may well exist there.
    SourceUnreadable,
    /// Mount point in the source that was not entered (`one_filesystem`).
    SourceOtherFs,
    /// The target could not be read here.
    TargetUnreadable,
    /// Mount point in the target that was not entered (`one_filesystem`).
    TargetOtherFs,
    /// Source directory without any file that matches the include filter.
    EmptyByFilter,
    /// `delete.mode = never`.
    DeleteDisabled,
    /// Directory that still contains entries that are kept.
    NotEmpty,
    /// A part of a conflict.
    PartOfConflict,
    /// Left out of this run by the user, see [`crate::Plan::leave_out`].
    LeftOut,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SpecialFile => "special file in the source, not copied",
            Self::Excluded => "excluded, left in the target",
            Self::SourceUnreadable => "source could not be read",
            Self::SourceOtherFs => "other filesystem in the source, not entered",
            Self::TargetUnreadable => "target could not be read",
            Self::TargetOtherFs => "other filesystem in the target, not entered",
            Self::EmptyByFilter => "no file matches the include filter",
            Self::DeleteDisabled => "only in the target, deleting is disabled",
            Self::NotEmpty => "directory contains entries that are kept",
            Self::PartOfConflict => "part of a conflict",
            Self::LeftOut => "left out of this run by the user",
        })
    }
}

/// Set by the comparison for entries that must not be processed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    Skip(SkipReason),
    Conflict(String),
}

/// One entry of the comparison, on either or both sides.
#[derive(Debug, Clone)]
pub struct DiffItem<'a> {
    /// Path relative to the root. Uses the spelling of the source where the entry (or a
    /// parent directory) exists there.
    pub rel_path: PathBuf,
    /// Path on the target if the name there differs in case. Parent directories are
    /// already spelled as in the source.
    pub target_path: Option<PathBuf>,
    pub diff: DiffKind,
    pub src: Option<&'a Entry>,
    pub dst: Option<&'a Entry>,
    pub hold: Option<Hold>,
    /// Directory on the target that contains entries that were not scanned.
    pub dst_hidden: bool,
    /// Index of the item of the parent directory; always smaller than the own index.
    pub parent: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub method: CompareMethod,
    pub mtime_tolerance_ms: u64,
    /// Time differences of exactly this many hours are ignored, too.
    pub ignore_time_shift_hours: Vec<u32>,
    /// Compare the times of directories.
    pub dir_times: bool,
    pub mode: bool,
    pub owner: bool,
    pub xattrs: XattrSelection,
    /// The target does not distinguish `Foto` and `foto`.
    pub case_insensitive: bool,
    /// How symlinks were treated when scanning the source. The target is always scanned
    /// with `CopyLink`, because a link there must never be followed.
    pub symlinks: SymlinkMode,
    /// Delete entries on the target that are excluded in the source.
    pub delete_excluded: bool,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            method: CompareMethod::SizeMtime,
            mtime_tolerance_ms: 2000,
            ignore_time_shift_hours: Vec::new(),
            dir_times: true,
            mode: true,
            owner: false,
            xattrs: XattrSelection::default(),
            case_insensitive: false,
            symlinks: SymlinkMode::CopyLink,
            delete_excluded: false,
            size_min: None,
            size_max: None,
        }
    }
}

impl CompareOptions {
    fn mtime_equal(&self, a: Timestamp, b: Timestamp) -> bool {
        let diff = a.abs_diff_ns(b);
        let tolerance = u128::from(self.mtime_tolerance_ms) * 1_000_000;
        diff <= tolerance
            || self.ignore_time_shift_hours.iter().any(|&h| {
                let shift = u128::from(h) * 3600 * 1_000_000_000;
                diff.abs_diff(shift) <= tolerance
            })
    }
}

#[derive(Debug)]
pub struct Comparison<'a> {
    /// Sorted by path; a directory comes before its contents.
    pub items: Vec<DiffItem<'a>>,
}

/// Compares two scans. The entries must have the order `scan` produces. The contents of
/// files are not read; `plan_job` does that afterwards if it is required.
pub fn compare<'a>(
    src: &'a ScanResult,
    dst: &'a ScanResult,
    opts: &CompareOptions,
) -> Comparison<'a> {
    let ci = opts.case_insensitive;
    let mut dst_hidden = HashSet::new();
    let dst_gaps = gaps(
        dst,
        ci,
        SkipReason::TargetUnreadable,
        SkipReason::TargetOtherFs,
    );
    for path in dst_gaps.keys() {
        // The gap may be the directory itself or an entry in it.
        dst_hidden.insert(path.clone());
        if let Some(pos) = path.iter().rposition(|&b| b == b'/') {
            dst_hidden.insert(path[..pos].to_vec());
        }
    }
    for e in &dst.excluded {
        if let Some(parent) = e.rel_path.parent() {
            dst_hidden.insert(key(parent, ci));
        }
    }
    let mut not_included_below = HashSet::new();
    for e in &src.excluded {
        if e.reason == ExcludeReason::NotIncluded {
            for dir in e.rel_path.ancestors().skip(1) {
                if !not_included_below.insert(key(dir, ci)) {
                    break;
                }
            }
        }
    }
    let join = Join {
        opts,
        src,
        dst,
        src_ends: subtree_ends(&src.entries),
        dst_ends: subtree_ends(&dst.entries),
        src_excluded: src
            .excluded
            .iter()
            .filter(|e| !opts.delete_excluded || e.reason == ExcludeReason::Symlink)
            .map(|e| key(&e.rel_path, ci))
            .collect(),
        dst_excluded: dst.excluded.iter().map(|e| key(&e.rel_path, ci)).collect(),
        src_gaps: gaps(
            src,
            ci,
            SkipReason::SourceUnreadable,
            SkipReason::SourceOtherFs,
        ),
        dst_gaps,
        dst_hidden,
        not_included_below,
    };
    let mut items = Vec::with_capacity(src.entries.len().max(dst.entries.len()));
    let root = Path::new("");
    join.level(
        &Level {
            src: 0..src.entries.len(),
            dst: 0..dst.entries.len(),
            rel: root,
            dst_dir: root,
            src_gap: join.src_gap(root),
            dst_gap: join.dst_gap(root),
            parent: None,
        },
        &mut items,
    );
    Comparison { items }
}

/// Byte representation of a path, folded if the target ignores case.
fn key(path: &Path, case_insensitive: bool) -> Vec<u8> {
    let bytes = path.as_os_str().as_bytes();
    if case_insensitive {
        fold(bytes).into_owned()
    } else {
        bytes.to_vec()
    }
}

/// Folds case one character at a time, as filesystems do (`ß` does not become `SS`).
fn fold(name: &[u8]) -> Cow<'_, [u8]> {
    if name.is_ascii() {
        return if name.iter().any(u8::is_ascii_lowercase) {
            Cow::Owned(name.to_ascii_uppercase())
        } else {
            Cow::Borrowed(name)
        };
    }
    match std::str::from_utf8(name) {
        Ok(s) => {
            let upper = |c: char| {
                let mut u = c.to_uppercase();
                match (u.next(), u.next()) {
                    (Some(single), None) => single,
                    _ => c,
                }
            };
            Cow::Owned(s.chars().map(upper).collect::<String>().into_bytes())
        }
        Err(_) => Cow::Owned(name.to_ascii_uppercase()),
    }
}

/// Places where a scan is incomplete, with the reason.
fn gaps(
    scan: &ScanResult,
    ci: bool,
    unreadable: SkipReason,
    other_fs: SkipReason,
) -> HashMap<Vec<u8>, SkipReason> {
    let mut map: HashMap<_, _> = scan
        .other_fs
        .iter()
        .map(|p| (key(p, ci), other_fs))
        .collect();
    for path in scan.errors.iter().filter_map(ScanError::path) {
        if let Ok(rel) = path.strip_prefix(&scan.root) {
            map.insert(key(rel, ci), unreadable);
        }
    }
    map
}

/// For every entry the index after the last entry below it.
fn subtree_ends(entries: &[Entry]) -> Vec<usize> {
    let mut ends = vec![entries.len(); entries.len()];
    let mut open: Vec<usize> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        while let Some(&top) = open.last() {
            if e.rel_path.starts_with(&entries[top].rel_path) {
                break;
            }
            ends[top] = i;
            open.pop();
        }
        open.push(i);
    }
    ends
}

fn name(e: &Entry) -> &[u8] {
    e.rel_path
        .file_name()
        .map(OsStrExt::as_bytes)
        .unwrap_or_default()
}

struct Join<'a, 'o> {
    opts: &'o CompareOptions,
    src: &'a ScanResult,
    dst: &'a ScanResult,
    src_ends: Vec<usize>,
    dst_ends: Vec<usize>,
    /// Entries that exist in the source but are excluded there and protect their
    /// counterpart on the target.
    src_excluded: HashSet<Vec<u8>>,
    dst_excluded: HashSet<Vec<u8>>,
    src_gaps: HashMap<Vec<u8>, SkipReason>,
    dst_gaps: HashMap<Vec<u8>, SkipReason>,
    /// Target directories with entries that were not scanned.
    dst_hidden: HashSet<Vec<u8>>,
    /// Source directories with files somewhere below that match no include pattern.
    not_included_below: HashSet<Vec<u8>>,
}

/// A pair of directories to be joined; one of the ranges may be empty.
struct Level<'p> {
    src: Range<usize>,
    dst: Range<usize>,
    /// Path of the directory for display and execution (spelling of the source).
    rel: &'p Path,
    /// Path of the directory as scanned on the target.
    dst_dir: &'p Path,
    /// Set if the contents are not completely known.
    src_gap: Option<SkipReason>,
    dst_gap: Option<SkipReason>,
    parent: Option<usize>,
}

/// Entries of the same name; at least one side is set.
#[derive(Default)]
struct Row {
    src: Option<usize>,
    dst: Option<usize>,
    hold: Option<Hold>,
}

impl<'a> Join<'a, '_> {
    fn src_gap(&self, path: &Path) -> Option<SkipReason> {
        lookup(&self.src_gaps, path, self.opts.case_insensitive)
    }

    fn dst_gap(&self, path: &Path) -> Option<SkipReason> {
        lookup(&self.dst_gaps, path, self.opts.case_insensitive)
    }

    fn contains(&self, set: &HashSet<Vec<u8>>, path: &Path) -> bool {
        !set.is_empty() && set.contains(&key(path, self.opts.case_insensitive))
    }

    fn src_name(&self, i: usize) -> &'a [u8] {
        name(&self.src.entries[i])
    }

    fn dst_name(&self, i: usize) -> &'a [u8] {
        name(&self.dst.entries[i])
    }

    /// Compares the contents of a pair of directories.
    fn level(&self, l: &Level<'_>, out: &mut Vec<DiffItem<'a>>) {
        for row in self.rows(l) {
            match (row.src, row.dst) {
                (Some(s), Some(d)) => self.pair(l, s, d, row.hold, out),
                (Some(s), None) => self.only_source(l, s, row.hold, out),
                (None, Some(d)) => self.only_target(l, d, row.hold, out),
                (None, None) => unreachable!("rows have at least one side"),
            }
        }
    }

    /// Joins the names of one directory level.
    fn rows(&self, l: &Level<'_>) -> Vec<Row> {
        let mut rows = Vec::new();
        let (mut s, mut d) = (l.src.start, l.dst.start);
        let mut unpaired = (false, false);
        loop {
            let order = match (s < l.src.end, d < l.dst.end) {
                (true, true) => self.src_name(s).cmp(self.dst_name(d)),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => break,
            };
            let mut row = Row::default();
            if order.is_le() {
                row.src = Some(s);
                s = self.src_ends[s];
            }
            if order.is_ge() {
                row.dst = Some(d);
                d = self.dst_ends[d];
            }
            unpaired.0 |= row.dst.is_none();
            unpaired.1 |= row.src.is_none();
            self.check_hidden_counterpart(l, &mut row);
            rows.push(row);
        }
        if self.opts.case_insensitive {
            self.hold_collisions(&mut rows);
        }
        if unpaired == (true, true) && self.pair_by_folded_name(&mut rows) {
            rows.sort_by(|a, b| self.row_name(a).cmp(self.row_name(b)));
        }
        rows
    }

    fn row_name(&self, row: &Row) -> &'a [u8] {
        match (row.src, row.dst) {
            (Some(s), _) => self.src_name(s),
            (_, Some(d)) => self.dst_name(d),
            _ => b"",
        }
    }

    /// An entry that seems to exist on one side only may be known to exist on the other
    /// one, although it is not part of the scan result.
    fn check_hidden_counterpart(&self, l: &Level<'_>, row: &mut Row) {
        match (row.src, row.dst) {
            (Some(s), None) => {
                if self.dst_excluded.is_empty() && self.dst_gaps.is_empty() {
                    return;
                }
                let path = l.dst_dir.join(name_path(self.src_name(s)));
                if self.contains(&self.dst_excluded, &path) {
                    row.hold = Some(Hold::Conflict(
                        "an excluded entry with this name exists in the target".into(),
                    ));
                } else {
                    row.hold = self.dst_gap(&path).map(Hold::Skip);
                }
            }
            (None, Some(d)) => {
                if self.src_excluded.is_empty() && self.src_gaps.is_empty() {
                    return;
                }
                let path = l.rel.join(name_path(self.dst_name(d)));
                if self.contains(&self.src_excluded, &path) {
                    row.hold = Some(Hold::Skip(SkipReason::Excluded));
                } else {
                    row.hold = self.src_gap(&path).map(Hold::Skip);
                }
            }
            _ => {}
        }
    }

    /// On a case-insensitive target, several source entries may claim the same name.
    /// None of them is copied, and what exists under this name is kept.
    fn hold_collisions(&self, rows: &mut [Row]) {
        let mut count: HashMap<Cow<'_, [u8]>, u32> = HashMap::new();
        for s in rows.iter().filter_map(|r| r.src) {
            *count.entry(fold(self.src_name(s))).or_default() += 1;
        }
        if count.values().all(|&n| n < 2) {
            return;
        }
        for row in rows {
            if count.get(&fold(self.row_name(row))).is_some_and(|&n| n > 1) {
                row.hold = Some(if row.src.is_some() {
                    Hold::Conflict(
                        "several source entries differ only in case, but the target ignores case"
                            .into(),
                    )
                } else {
                    Hold::Skip(SkipReason::PartOfConflict)
                });
            }
        }
    }

    /// Pairs the remaining entries whose names differ only in case, if the assignment is
    /// unambiguous. Returns whether anything was paired.
    fn pair_by_folded_name(&self, rows: &mut Vec<Row>) -> bool {
        // Folded name → (row, number of rows)
        let mut only_dst: HashMap<Cow<'_, [u8]>, (usize, u32)> = HashMap::new();
        let mut only_src: HashMap<Cow<'_, [u8]>, (usize, u32)> = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            let map = match (row.src, row.dst) {
                (Some(_), None) if row.hold.is_none() => &mut only_src,
                (None, Some(_)) => &mut only_dst,
                _ => continue,
            };
            map.entry(fold(self.row_name(row))).or_insert((i, 0)).1 += 1;
        }
        let mut paired = false;
        for (folded, (s_row, s_count)) in only_src {
            let Some(&(d_row, d_count)) = only_dst.get(&folded) else {
                continue;
            };
            if s_count != 1 || d_count != 1 {
                continue;
            }
            let (Some(s), Some(d)) = (rows[s_row].src, rows[d_row].dst) else {
                continue;
            };
            if rows[d_row].hold.is_some() {
                if self.opts.case_insensitive {
                    rows[s_row].hold = Some(Hold::Conflict(
                        "an entry that must be kept has the same name in the target".into(),
                    ));
                }
                continue;
            }
            let same_type = self.src.entries[s]
                .kind
                .same_type(&self.dst.entries[d].kind);
            // Where case matters, entries of different type have nothing to do with
            // each other.
            if self.opts.case_insensitive || same_type {
                rows[s_row].dst = rows[d_row].dst.take();
                paired = true;
            }
        }
        rows.retain(|r| r.src.is_some() || r.dst.is_some());
        paired
    }

    fn only_source(
        &self,
        l: &Level<'_>,
        s: usize,
        hold: Option<Hold>,
        out: &mut Vec<DiffItem<'a>>,
    ) {
        let src = &self.src.entries[s];
        let hold = hold.or_else(|| {
            l.dst_gap.map(Hold::Skip).or_else(|| {
                matches!(src.kind, Kind::Other).then_some(Hold::Skip(SkipReason::SpecialFile))
            })
        });
        let descend = src.kind.is_dir() && hold.is_none();
        let rel_path = l.rel.join(name_path(name(src)));
        let index = out.len();
        out.push(DiffItem {
            rel_path: rel_path.clone(),
            target_path: None,
            diff: DiffKind::OnlySource,
            src: Some(src),
            dst: None,
            hold,
            dst_hidden: false,
            parent: l.parent,
        });
        if !descend {
            return;
        }
        self.level(
            &Level {
                src: s + 1..self.src_ends[s],
                dst: 0..0,
                rel: &rel_path,
                dst_dir: &l.dst_dir.join(name_path(name(src))),
                src_gap: None,
                dst_gap: None,
                parent: Some(index),
            },
            out,
        );
        // Do not create directories that are only empty because of the include filter.
        let is_empty = || {
            out[index + 1..]
                .iter()
                .all(|i| i.src.is_some_and(|e| e.kind.is_dir()))
        };
        if self.contains(&self.not_included_below, &src.rel_path)
            && self.src_gap(&src.rel_path).is_none()
            && is_empty()
        {
            out.truncate(index + 1);
            out[index].hold = Some(Hold::Skip(SkipReason::EmptyByFilter));
        }
    }

    fn only_target(
        &self,
        l: &Level<'_>,
        d: usize,
        hold: Option<Hold>,
        out: &mut Vec<DiffItem<'a>>,
    ) {
        let dst = &self.dst.entries[d];
        let hold = hold.or_else(|| l.src_gap.map(Hold::Skip)).or_else(|| {
            self.is_ignored(dst)
                .then_some(Hold::Skip(SkipReason::Excluded))
        });
        let descend = dst.kind.is_dir() && hold.is_none();
        let rel_path = l.rel.join(name_path(name(dst)));
        let index = out.len();
        out.push(DiffItem {
            rel_path: rel_path.clone(),
            target_path: None,
            diff: DiffKind::OnlyTarget,
            src: None,
            dst: Some(dst),
            hold,
            dst_hidden: self.is_hidden(dst),
            parent: l.parent,
        });
        if descend {
            self.level(
                &Level {
                    src: 0..0,
                    dst: d + 1..self.dst_ends[d],
                    rel: &rel_path,
                    dst_dir: &dst.rel_path,
                    src_gap: None,
                    dst_gap: None,
                    parent: Some(index),
                },
                out,
            );
        }
    }

    /// Would this target entry have been excluded in the source? Size limits and the
    /// handling of symlinks are not applied when scanning the target.
    fn is_ignored(&self, dst: &Entry) -> bool {
        match dst.kind {
            Kind::Symlink { .. } => self.opts.symlinks == SymlinkMode::Skip,
            Kind::File => {
                !self.opts.delete_excluded
                    && (self.opts.size_min.is_some_and(|min| dst.size < min)
                        || self.opts.size_max.is_some_and(|max| dst.size > max))
            }
            _ => false,
        }
    }

    fn is_hidden(&self, dst: &Entry) -> bool {
        dst.kind.is_dir() && self.contains(&self.dst_hidden, &dst.rel_path)
    }

    fn pair(
        &self,
        l: &Level<'_>,
        s: usize,
        d: usize,
        hold: Option<Hold>,
        out: &mut Vec<DiffItem<'a>>,
    ) {
        let (src, dst) = (&self.src.entries[s], &self.dst.entries[d]);
        let same_name = name(src) == name(dst);
        let rel_path = l.rel.join(name_path(name(src)));
        let target_path = (!same_name).then(|| l.rel.join(name_path(name(dst))));
        let same_type = src.kind.same_type(&dst.kind);

        let hold = hold.or_else(|| {
            if matches!(src.kind, Kind::Other) {
                Some(Hold::Skip(SkipReason::SpecialFile))
            } else if !same_type && dst.kind.is_symlink() && self.is_ignored(dst) {
                Some(Hold::Conflict(
                    "a symlink with this name exists in the target, but symlinks are skipped"
                        .into(),
                ))
            } else {
                None
            }
        });
        let diff = if same_type {
            let mut reasons = self.reasons(src, dst);
            reasons.set(DiffReasons::NAME_CASE, !same_name);
            if reasons.is_empty() {
                DiffKind::Equal
            } else {
                DiffKind::Differs(reasons)
            }
        } else {
            DiffKind::TypeMismatch {
                src: src.kind.clone(),
                dst: dst.kind.clone(),
            }
        };

        let descend = hold.is_none();
        let index = out.len();
        // The contents of a directory that has to make way keep their path.
        let contents = match &target_path {
            Some(p) if !same_type && dst.kind.is_dir() => p.clone(),
            _ => rel_path.clone(),
        };
        out.push(DiffItem {
            rel_path,
            target_path,
            diff,
            src: Some(src),
            dst: Some(dst),
            hold,
            dst_hidden: self.is_hidden(dst),
            parent: l.parent,
        });
        if !descend || !(src.kind.is_dir() || dst.kind.is_dir()) {
            return;
        }
        // For anything but a directory the range is empty.
        let gap = |g: Option<SkipReason>| if same_type { g } else { None };
        self.level(
            &Level {
                src: s + 1..self.src_ends[s],
                dst: d + 1..self.dst_ends[d],
                rel: &contents,
                dst_dir: &dst.rel_path,
                src_gap: gap(self.src_gap(&src.rel_path)),
                dst_gap: gap(self.dst_gap(&dst.rel_path)),
                parent: Some(index),
            },
            out,
        );
    }

    /// Differences of two entries of the same type.
    fn reasons(&self, src: &Entry, dst: &Entry) -> DiffReasons {
        let o = self.opts;
        let mut r = DiffReasons::empty();
        let mtime = o.method != CompareMethod::SizeOnly && !o.mtime_equal(src.mtime, dst.mtime);
        match (&src.kind, &dst.kind) {
            (Kind::File, _) => {
                r.set(DiffReasons::SIZE, src.size != dst.size);
                r.set(DiffReasons::MTIME, mtime);
            }
            (Kind::Dir, _) => r.set(DiffReasons::MTIME, mtime && o.dir_times),
            (Kind::Symlink { target: a }, Kind::Symlink { target: b }) => {
                // Compared as bytes: `Path` would treat `a/` and `a` as equal.
                r.set(DiffReasons::LINK_TARGET, a.as_os_str() != b.as_os_str());
            }
            _ => {}
        }
        // Symlinks have neither a mode of their own nor user attributes.
        let is_link = src.kind.is_symlink();
        r.set(
            DiffReasons::MODE,
            o.mode && !is_link && src.mode != dst.mode,
        );
        r.set(
            DiffReasons::OWNER,
            o.owner && (src.uid, src.gid) != (dst.uid, dst.gid),
        );
        if o.xattrs.any() && !is_link && (src.kind.is_dir() || !r.intersects(DiffReasons::CONTENT))
        {
            let follow = o.symlinks == SymlinkMode::Follow;
            let a = crate::xattr::read(&self.src.root.join(&src.rel_path), follow, o.xattrs);
            let b = crate::xattr::read(&self.dst.root.join(&dst.rel_path), false, o.xattrs);
            r.set(DiffReasons::XATTR, a.is_err() || b.is_err() || a != b);
        }
        r
    }
}

fn name_path(name: &[u8]) -> &Path {
    Path::new(std::ffi::OsStr::from_bytes(name))
}

fn lookup(map: &HashMap<Vec<u8>, SkipReason>, path: &Path, ci: bool) -> Option<SkipReason> {
    if map.is_empty() {
        return None;
    }
    map.get(&key(path, ci)).copied()
}
