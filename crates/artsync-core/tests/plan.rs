//! Tests of comparison and plan with temporary directories.
//!
//! Most tests also execute the plan. Afterwards, planning again must find nothing to do,
//! which proves that the plan is complete and correctly ordered.

use std::fs::{self, File, FileTimes, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use artsync_config::{CompareMethod, DeleteMode, FsyncMode, Job, SymlinkMode};
use artsync_core::compare::SkipReason;
use artsync_core::exec::Event;
use artsync_core::plan::{PlanError, PlanSummary, SafetyWarning, build_plan};
use artsync_core::scan::ScanControl;
use artsync_core::{
    Action, Allow, DiffKind, DiffReasons, Filter, Kind, Plan, PlanOptions, RunControl, RunStatus,
    ScanOptions, TargetInfo, execute, plan_job, scan,
};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    job: Job,
}

const T0: u64 = 1_700_000_000;

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (s, t) = (dir.path().join("source"), dir.path().join("target"));
        fs::create_dir(&s).unwrap();
        fs::create_dir(&t).unwrap();
        let mut job = Job::new("test", s, t);
        // Small trees exceed the limit all the time.
        job.safety.max_delete_percent = 100;
        // Waiting for the disk hundreds of times would take half a minute.
        job.behaviour.fsync = FsyncMode::Off;
        Self { _dir: dir, job }
    }

    fn src(&self, rel: &str) -> PathBuf {
        self.job.source.join(rel)
    }

    fn dst(&self, rel: &str) -> PathBuf {
        self.job.target.join(rel)
    }

    fn src_file(&self, rel: &str, content: &str) {
        write(&self.src(rel), content, T0);
    }

    fn dst_file(&self, rel: &str, content: &str) {
        write(&self.dst(rel), content, T0);
    }

    fn both(&self, rel: &str, content: &str) {
        self.src_file(rel, content);
        self.dst_file(rel, content);
    }

    /// Plans and checks that this changed neither side.
    fn plan(&self) -> Plan {
        let before = (
            snapshot(&self.job.source),
            self.job.target.exists().then(|| snapshot(&self.job.target)),
        );
        let plan = plan_job(
            "test",
            &self.job,
            &PlanOptions::default(),
            &ScanControl::default(),
        )
        .unwrap();
        let after = (
            snapshot(&self.job.source),
            self.job.target.exists().then(|| snapshot(&self.job.target)),
        );
        assert_eq!(before, after, "planning must not change anything");
        plan
    }

    /// Applies the plan and checks that the target is then a mirror of the source.
    fn apply_and_verify(&self, plan: &Plan) {
        let allow = Allow {
            create_target: true,
            ..Allow::default()
        };
        let report = execute(plan, &self.job, &allow, &RunControl::default(), &|e| {
            if matches!(e, Event::Failed(_) | Event::Warning(_)) {
                panic!("{e:?}")
            }
        })
        .unwrap();
        assert_eq!(report.status(), RunStatus::Success, "{report:?}");
        assert_eq!(done(&report.done), done(&plan.summary));
        let again = self.plan();
        assert!(!again.summary.has_changes(), "{:#?}", again.items);
    }
}

/// Everything that is executed; the rest is only counted by the plan.
fn done(s: &PlanSummary) -> PlanSummary {
    PlanSummary {
        skip: Default::default(),
        equal: 0,
        ..s.clone()
    }
}

fn mtime(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn set_mtime(path: &Path, secs: u64) {
    let t = FileTimes::new().set_modified(mtime(secs));
    File::open(path).unwrap().set_times(t).unwrap();
}

fn write(path: &Path, content: &str, secs: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    set_mtime(path, secs);
}

/// Everything observable about a tree, including the time of the last change.
fn snapshot(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let m = fs::metadata(&dir).unwrap();
        out.push(format!("{dir:?} {} {}", m.ctime(), m.ctime_nsec()));
        let Ok(list) = fs::read_dir(&dir) else {
            continue;
        };
        for e in list {
            let e = e.unwrap();
            let m = e.metadata().unwrap();
            out.push(format!(
                "{:?} {} {} {} {}",
                e.path(),
                m.ino(),
                m.size(),
                m.ctime(),
                m.ctime_nsec()
            ));
            if m.is_dir() {
                dirs.push(e.path());
            }
        }
    }
    out.sort();
    out
}

/// `action path` for all items except times of directories.
fn lines(plan: &Plan) -> Vec<String> {
    plan.items
        .iter()
        .filter(|i| i.action != Action::SetDirTimes)
        .map(|i| {
            let action = match &i.action {
                Action::CreateDir => "mkdir",
                Action::CopyNew => "copy",
                Action::Overwrite => "overwrite",
                Action::HardLink => "hardlink",
                Action::UpdateMeta => "meta",
                Action::SetDirTimes => "times",
                Action::RenameCase => "rename",
                Action::DeleteFile => "delete",
                Action::DeleteDir => "rmdir",
                Action::Skip(_) => "skip",
                Action::Conflict(_) => "conflict",
            };
            format!("{action} {}", i.rel_path.display())
        })
        .collect()
}

fn skip_reason(plan: &Plan, path: &str) -> Option<SkipReason> {
    plan.items.iter().find_map(|i| match i.action {
        Action::Skip(r) if i.rel_path == Path::new(path) => Some(r),
        _ => None,
    })
}

#[test]
fn new_changed_and_surplus_entries() {
    let f = Fixture::new();
    f.both("same.txt", "same");
    f.src_file("new/sub/a.txt", "12345");
    f.src_file("size.txt", "longer");
    f.dst_file("size.txt", "short");
    f.src_file("time.txt", "x");
    f.dst_file("time.txt", "x");
    set_mtime(&f.dst("time.txt"), T0 + 100);
    f.src_file("mode.txt", "x");
    f.dst_file("mode.txt", "x");
    fs::set_permissions(f.src("mode.txt"), Permissions::from_mode(0o600)).unwrap();
    f.dst_file("old/sub/b.txt", "bye");
    symlink("same.txt", f.src("link")).unwrap();
    symlink("elsewhere", f.dst("link")).unwrap();
    symlink("same.txt", f.src("new-link")).unwrap();

    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        [
            "mkdir new",
            "mkdir new/sub",
            "copy new/sub/a.txt",
            "overwrite size.txt",
            "overwrite time.txt",
            "overwrite link",
            "copy new-link",
            "meta mode.txt",
            "delete old/sub/b.txt",
            "rmdir old/sub",
            "rmdir old",
        ]
    );
    let s = &plan.summary;
    assert_eq!((s.copy_new.count, s.copy_new.bytes), (2, 5));
    assert_eq!((s.overwrite.count, s.overwrite.bytes), (3, 7));
    assert_eq!((s.delete_file.count, s.delete_file.bytes), (1, 3));
    assert_eq!(s.equal, 1);
    let diff = |p: &str| {
        let item = plan.items.iter().find(|i| i.rel_path == Path::new(p));
        item.unwrap().diff.clone()
    };
    assert_eq!(diff("size.txt"), DiffKind::Differs(DiffReasons::SIZE));
    assert_eq!(diff("time.txt"), DiffKind::Differs(DiffReasons::MTIME));
    assert_eq!(diff("mode.txt"), DiffKind::Differs(DiffReasons::MODE));
    assert_eq!(diff("link"), DiffKind::Differs(DiffReasons::LINK_TARGET));
    f.apply_and_verify(&plan);
}

#[test]
fn identical_trees_need_nothing() {
    let f = Fixture::new();
    f.both("a/b.txt", "x");
    f.both("a-b/c.txt", "x");
    set_mtime(&f.src("a"), T0);
    set_mtime(&f.dst("a"), T0);
    let plan = f.plan();
    assert!(plan.items.is_empty(), "{:?}", plan.items);
    assert_eq!(plan.summary.equal, 4);
    assert!(plan.is_clean());
    assert_eq!(plan.space.needed, 0);
}

#[test]
fn directory_times_come_last_and_bottom_up() {
    let f = Fixture::new();
    f.src_file("a/b/new.txt", "x");
    f.both("untouched/x", "x");
    for d in ["a/b", "a", "untouched"] {
        set_mtime(&f.src(d), T0);
    }
    set_mtime(&f.dst("untouched"), T0 + 50);
    let plan = f.plan();
    let tail: Vec<_> = plan.items[plan.items.len() - 3..]
        .iter()
        .map(|i| (i.action.clone(), i.rel_path.to_str().unwrap()))
        .collect();
    assert_eq!(
        tail,
        [
            (Action::SetDirTimes, "untouched"),
            (Action::SetDirTimes, "a/b"),
            (Action::SetDirTimes, "a"),
        ]
    );
    f.apply_and_verify(&plan);
}

#[test]
fn mtime_tolerance_and_time_shift() {
    let changed = |offset: i64, tolerance: u64, shift: &[u32]| {
        let mut f = Fixture::new();
        f.src_file("f", "x");
        f.dst_file("f", "x");
        set_mtime(&f.dst("f"), T0.checked_add_signed(offset).unwrap());
        f.job.compare.mtime_tolerance_ms = tolerance;
        f.job.compare.ignore_time_shift_hours = shift.to_vec();
        f.plan().summary.overwrite.count == 1
    };
    assert!(!changed(2, 2000, &[]));
    assert!(!changed(-2, 2000, &[]));
    assert!(changed(3, 2000, &[]));
    assert!(changed(1, 0, &[]));
    // An hour off, in both directions and within the tolerance.
    assert!(changed(3600, 2000, &[]));
    assert!(!changed(3600, 2000, &[1]));
    assert!(!changed(-3602, 2000, &[1]));
    assert!(changed(3603, 2000, &[1]));
    assert!(changed(7200, 2000, &[1]));
    assert!(!changed(7200, 2000, &[1, 2]));
}

#[test]
fn tolerance_is_exact_below_a_millisecond() {
    let f = Fixture::new();
    f.src_file("f", "x");
    f.dst_file("f", "x");
    let t = FileTimes::new().set_modified(mtime(T0) + Duration::from_nanos(2_000_000_001));
    File::open(f.dst("f")).unwrap().set_times(t).unwrap();
    assert_eq!(f.plan().summary.overwrite.count, 1);
}

#[test]
fn newer_target_is_overwritten_and_size_only_ignores_time() {
    let mut f = Fixture::new();
    f.src_file("f", "x");
    f.dst_file("f", "y");
    set_mtime(&f.dst("f"), T0 + 1000);
    assert_eq!(lines(&f.plan()), ["overwrite f"]);
    f.job.compare.method = CompareMethod::SizeOnly;
    assert!(f.plan().items.is_empty());
}

#[test]
fn contents_are_compared() {
    let mut f = Fixture::new();
    f.both("d/same", "abc");
    f.both("d/empty", "");
    // Same size and time.
    f.src_file("d/damaged", "abc");
    f.dst_file("d/damaged", "abX");
    // Other time, but the same contents.
    f.src_file("d/touched", "abc");
    write(&f.dst("d/touched"), "abc", T0 - 500);
    f.src_file("d/changed", "abc");
    write(&f.dst("d/changed"), "xyz", T0 - 500);
    f.src_file("d/longer", "abcd");
    f.dst_file("d/longer", "abc");
    // As if `cp` had been used.
    f.src_file("d/Case", "abc");
    f.dst_file("d/case", "abc");
    assert!(!lines(&f.plan()).iter().any(|l| l.contains("damaged")));

    f.job.compare.method = CompareMethod::Hash;
    let plan = f.plan();
    let diff = |name: &str| {
        let i = plan.items.iter().find(|i| i.rel_path.ends_with(name));
        i.map(|i| (i.action.clone(), i.diff.clone()))
    };
    let differs = |a: Action, r| Some((a, DiffKind::Differs(r)));
    use DiffReasons as R;
    assert_eq!(diff("same"), None);
    assert_eq!(diff("empty"), None);
    assert_eq!(diff("damaged"), differs(Action::Overwrite, R::CONTENTS));
    assert_eq!(diff("touched"), differs(Action::UpdateMeta, R::TIME));
    assert_eq!(
        diff("changed"),
        differs(Action::Overwrite, R::CONTENTS | R::MTIME)
    );
    assert_eq!(diff("longer"), differs(Action::Overwrite, R::SIZE));
    assert_eq!(diff("Case"), differs(Action::RenameCase, R::NAME_CASE));
    let warning = SafetyWarning::SameTimeOtherContents { files: 1 };
    assert!(plan.warnings.contains(&warning), "{:?}", plan.warnings);
    // The warning belongs to the entry.
    let mut rest = plan.clone();
    let damaged = |i: &artsync_core::PlanItem| i.rel_path.ends_with("damaged");
    rest.leave_out(&plan.items.iter().map(damaged).collect::<Vec<_>>());
    assert!(!rest.warnings.contains(&warning));
    f.apply_and_verify(&plan);
    assert_eq!(fs::read_to_string(f.dst("d/damaged")).unwrap(), "abc");
}

#[test]
fn times_do_not_matter_for_contents_if_they_are_not_kept() {
    let mut f = Fixture::new();
    f.src_file("f", "abc");
    write(&f.dst("f"), "abc", T0 - 500);
    f.job.compare.method = CompareMethod::Hash;
    f.job.metadata.times = false;
    assert!(f.plan().items.is_empty());
}

#[test]
fn comparing_contents_once() {
    let f = Fixture::new();
    f.src_file("f", "abc");
    f.dst_file("f", "abX");
    let opts = PlanOptions {
        contents: true,
        ..PlanOptions::default()
    };
    let control = ScanControl::default();
    let plan = plan_job("x", &f.job, &opts, &control).unwrap();
    assert_eq!(lines(&plan), ["overwrite f"]);
    assert_eq!(control.describe(), "contents: 3 B of 3 B");
    assert!(f.plan().items.is_empty());
}

#[test]
fn unreadable_contents() {
    if fs::read("/proc/1/environ").is_ok() {
        return; // root can read everything
    }
    let mut f = Fixture::new();
    f.job.compare.method = CompareMethod::Hash;
    f.job.metadata.mode = false;
    for name in ["source", "target"] {
        f.both(name, "abc");
    }
    f.dst_file("surplus", "");
    let none = Permissions::from_mode(0o000);
    fs::set_permissions(f.src("source"), none.clone()).unwrap();
    fs::set_permissions(f.dst("target"), none).unwrap();
    let plan = f.plan();
    // What cannot be read in the source must stay as it is in the target.
    assert_eq!(
        lines(&plan),
        ["overwrite target", "delete surplus", "skip source"]
    );
    assert_eq!((plan.errors.len(), plan.source_errors), (2, 1));
    assert!(plan.deletions_postponed());
}

#[test]
fn type_changes_clear_the_way_first() {
    let f = Fixture::new();
    f.src_file("a", "now a file");
    f.dst_file("a/sub/x", "x");
    f.dst_file("a/y", "y");
    f.src_file("b/x", "now a directory");
    f.dst_file("b", "b");
    f.src_file("c", "c");
    symlink("b", f.dst("c")).unwrap();
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        [
            "delete c",
            "delete b",
            "delete a/y",
            "delete a/sub/x",
            "rmdir a/sub",
            "rmdir a",
            "mkdir b",
            "copy a",
            "copy b/x",
            "copy c",
        ]
    );
    f.apply_and_verify(&plan);
}

#[test]
fn delete_never_keeps_everything() {
    let mut f = Fixture::new();
    f.job.delete.mode = DeleteMode::Never;
    f.src_file("a", "file");
    f.dst_file("a/x", "x");
    f.dst_file("old/x", "x");
    let plan = f.plan();
    assert_eq!(plan.summary.deletions(), 0);
    assert_eq!(plan.summary.conflict.count, 1);
    assert_eq!(
        skip_reason(&plan, "old/x"),
        Some(SkipReason::DeleteDisabled)
    );
    assert_eq!(skip_reason(&plan, "a/x"), Some(SkipReason::PartOfConflict));
    assert!(!plan.is_clean());
}

#[test]
fn excluded_entries_in_the_target_stay() {
    let mut f = Fixture::new();
    f.job.filter.exclude = vec!["*.log".into(), "cache/".into()];
    f.src_file("a", "a");
    f.dst_file("old/x", "x");
    f.dst_file("old/keep/y.log", "y");
    f.dst_file("cache/z", "z");
    let plan = f.plan();
    // `old` cannot be removed, because an excluded file remains in it.
    assert_eq!(
        lines(&plan),
        ["copy a", "delete old/x", "skip old", "skip old/keep"]
    );
    assert_eq!(skip_reason(&plan, "old"), Some(SkipReason::NotEmpty));
    f.apply_and_verify(&plan);
    assert!(f.dst("old/keep/y.log").exists() && f.dst("cache/z").exists());

    f.job.filter.delete_excluded_in_target = true;
    let plan = f.plan();
    assert_eq!(plan.summary.delete_file.count, 2);
    f.apply_and_verify(&plan);
    assert!(!f.dst("old").exists() && !f.dst("cache").exists());
}

#[test]
fn excluded_entry_in_the_way_is_a_conflict() {
    let mut f = Fixture::new();
    // Only directories named `build` are excluded, so the file is not.
    f.job.filter.exclude = vec!["build/".into()];
    f.src_file("build", "script");
    f.dst_file("build/out", "x");
    assert_eq!(lines(&f.plan()), ["conflict build"]);
}

#[test]
fn size_limits_do_not_cause_deletions() {
    let mut f = Fixture::new();
    f.job.filter.size_max = Some(5);
    // Grew beyond the limit: the old version stays.
    f.src_file("grown", "0123456789");
    f.dst_file("grown", "0");
    // Shrunk below the limit: a regular change, although the old version is too large.
    f.src_file("shrunk", "0");
    f.dst_file("shrunk", "0123456789");
    // Too large and gone from the source: excluded, stays.
    f.dst_file("large", "0123456789");
    f.dst_file("small", "0");
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        [
            "overwrite shrunk",
            "delete small",
            "skip grown",
            "skip large"
        ]
    );
    f.apply_and_verify(&plan);
}

#[test]
fn include_filter_creates_no_empty_directories() {
    let mut f = Fixture::new();
    f.job.filter.include = vec!["*.txt".into()];
    f.src_file("docs/a.txt", "a");
    f.src_file("code/src/main.rs", "fn main() {}");
    fs::create_dir(f.src("really-empty")).unwrap();
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        [
            "mkdir docs",
            "mkdir really-empty",
            "copy docs/a.txt",
            "skip code"
        ]
    );
    assert_eq!(skip_reason(&plan, "code"), Some(SkipReason::EmptyByFilter));
    f.apply_and_verify(&plan);
}

#[test]
fn skipped_symlinks_stay_in_the_target() {
    let mut f = Fixture::new();
    f.job.behaviour.symlinks = SymlinkMode::Skip;
    f.src_file("file", "x");
    symlink("file", f.src("src-link")).unwrap();
    f.dst_file("src-link", "was a file once");
    symlink("nowhere", f.dst("dst-link")).unwrap();
    symlink("nowhere", f.dst("file")).unwrap();
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        ["skip dst-link", "conflict file", "skip src-link"]
    );
}

#[test]
fn followed_symlinks_never_reach_through_the_target() {
    let mut f = Fixture::new();
    f.job.behaviour.symlinks = SymlinkMode::Follow;
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("precious"), "x").unwrap();
    f.src_file("a", "a");
    symlink("a", f.src("link")).unwrap();
    symlink(outside.path(), f.dst("dir")).unwrap();
    let plan = f.plan();
    // The link itself is deleted, not what it points to.
    assert_eq!(lines(&plan), ["copy a", "copy link", "delete dir"]);
    f.apply_and_verify(&plan);
    assert!(outside.path().join("precious").exists());
    assert!(fs::symlink_metadata(f.dst("link")).unwrap().is_file());
}

#[test]
fn unreadable_directories_are_not_mistaken_for_empty_ones() {
    if fs::metadata("/proc/self").unwrap().uid() == 0 {
        return; // permissions do not apply to root
    }
    let f = Fixture::new();
    f.both("src-locked/x", "x");
    f.both("dst-locked/x", "x");
    f.src_file("dst-locked/new", "x");
    f.dst_file("gone/locked/x", "x");
    let locked = [
        f.src("src-locked"),
        f.dst("dst-locked"),
        f.dst("gone/locked"),
    ];
    let chmod = |mode| {
        for p in &locked {
            fs::set_permissions(p, Permissions::from_mode(mode)).unwrap();
        }
    };
    chmod(0o000);
    let plan = plan_job(
        "x",
        &f.job,
        &PlanOptions::default(),
        &ScanControl::default(),
    );
    chmod(0o755);
    let plan = plan.unwrap();
    assert_eq!(plan.errors.len(), 3);
    assert!(!plan.is_clean());
    assert_eq!(plan.summary.deletions(), 0, "{:?}", plan.items);
    assert_eq!(plan.summary.copy_new.count, 0, "{:?}", plan.items);
    let r = |p| skip_reason(&plan, p);
    assert_eq!(r("src-locked/x"), Some(SkipReason::SourceUnreadable));
    assert_eq!(r("dst-locked/new"), Some(SkipReason::TargetUnreadable));
    assert_eq!(r("gone"), Some(SkipReason::NotEmpty));
}

#[test]
fn special_files_are_skipped() {
    let f = Fixture::new();
    let fifo = |p: PathBuf| assert!(Command::new("mkfifo").arg(p).status().unwrap().success());
    fifo(f.src("fifo"));
    fifo(f.dst("old-fifo"));
    let plan = f.plan();
    assert_eq!(lines(&plan), ["delete old-fifo", "skip fifo"]);
}

#[test]
fn version_directory_is_left_alone() {
    let mut f = Fixture::new();
    f.job.delete.mode = DeleteMode::Versioned;
    f.src_file("a", "a");
    f.dst_file(".artsync-versions/2026/x", "x");
    f.dst_file("old", "0123456789");
    let plan = f.plan();
    assert_eq!(lines(&plan), ["copy a", "delete old"]);
    assert_eq!(plan.delete_mode, DeleteMode::Versioned);
    // Moving to the versions does not free anything.
    assert!(plan.items.iter().all(|i| i.frees == 0));

    f.job.delete.version_dir = f.dst("archive");
    f.dst_file("archive/y", "y");
    let plan = f.plan();
    assert!(!lines(&plan).iter().any(|l| l.contains("archive")));
}

#[test]
fn names_that_differ_only_in_case_are_renamed() {
    let f = Fixture::new();
    f.both("Fotos/Bild.JPG", "x");
    fs::rename(f.dst("Fotos/Bild.JPG"), f.dst("Fotos/bild.jpg")).unwrap();
    f.src_file("Fotos/Neu.txt", "changed");
    f.dst_file("Fotos/neu.txt", "x");
    f.dst_file("Fotos/old", "x");
    fs::rename(f.dst("Fotos"), f.dst("fotos")).unwrap();
    // Ambiguous: two candidates in the target.
    f.src_file("Doc", "x");
    f.dst_file("doc", "x");
    f.dst_file("DOC", "x");
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        [
            "rename Fotos",
            "rename Fotos/Bild.JPG",
            "rename Fotos/Neu.txt",
            "copy Doc",
            "overwrite Fotos/Neu.txt",
            "delete DOC",
            "delete Fotos/old",
            "delete doc",
        ]
    );
    let from: Vec<_> = plan
        .items
        .iter()
        .filter_map(|i| i.rename_from.as_deref()?.to_str())
        .collect();
    assert_eq!(from, ["fotos", "Fotos/bild.jpg", "Fotos/neu.txt"]);
    f.apply_and_verify(&plan);
}

/// Plans as if the target had the given properties.
fn plan_with(f: &Fixture, info: &TargetInfo) -> Plan {
    let s = |p: &Path| scan(p, &Filter::all(), &ScanOptions::default()).unwrap();
    build_plan("x", &f.job, &s(&f.job.source), &s(&f.job.target), info)
}

#[test]
fn collisions_on_a_case_insensitive_target() {
    let f = Fixture::new();
    f.src_file("Foto", "1");
    f.src_file("foto", "2");
    f.src_file("Dir/a", "1");
    f.src_file("dir/b", "2");
    f.src_file("Straße", "x");
    f.src_file("STRASSE", "x");
    f.src_file("ÄRGER", "x");
    f.dst_file("ärger/x", "directory in the way");
    f.dst_file("FOTO", "older backup");
    let info = TargetInfo {
        case_insensitive: true,
        ..TargetInfo::default()
    };
    let plan = plan_with(&f, &info);
    assert_eq!(
        lines(&plan),
        [
            "delete ärger/x",
            "rmdir ärger",
            "copy STRASSE",
            "copy Straße",
            "copy ÄRGER",
            "conflict Dir",
            "skip FOTO",
            "conflict Foto",
            "conflict dir",
            "conflict foto",
        ]
    );
    // Where case matters, these are simply different names.
    let plan = plan_with(&f, &TargetInfo::default());
    assert_eq!(plan.summary.conflict.count, 0);
}

#[test]
fn restrictions_of_the_target_filesystem() {
    let mut f = Fixture::new();
    f.src_file("a:b", "x");
    f.src_file("dir?/x", "x");
    f.src_file("large", "0123456789");
    f.both("mode", "x");
    fs::set_permissions(f.src("mode"), Permissions::from_mode(0o600)).unwrap();
    symlink("large", f.src("link")).unwrap();
    let info = TargetInfo {
        fs_type: "vfat".into(),
        unix_permissions: false,
        symlinks: false,
        forbidden_chars: ":?",
        max_file_size: Some(9),
        ..TargetInfo::default()
    };
    let plan = plan_with(&f, &info);
    assert_eq!(
        lines(&plan),
        [
            "conflict a:b",
            "conflict dir?",
            "skip dir?/x",
            "conflict large",
            "conflict link",
        ]
    );
    assert!(matches!(
        plan.warnings[..],
        [SafetyWarning::PermissionsNotSupported { .. }]
    ));
    f.job.metadata.mode = false;
    f.job.metadata.owner = artsync_config::OwnerMode::Never;
    assert!(plan_with(&f, &info).warnings.is_empty());
}

#[test]
fn space_check_covers_the_peak() {
    let f = Fixture::new();
    f.src_file("new", &"x".repeat(5000));
    f.dst_file("old", &"x".repeat(50_000));
    let mut info = TargetInfo {
        block_size: 4096,
        available: 10_000,
        total: 100_000,
        ..TargetInfo::default()
    };
    // The surplus file is deleted after copying, so it does not help.
    let plan = plan_with(&f, &info);
    assert_eq!(plan.space.needed, 8192);
    assert_eq!(plan.space.change, 8192 - 53_248);
    assert_eq!(plan.space.reserve, 1000);
    assert!(plan.space.sufficient);
    info.available = 9000;
    let plan = plan_with(&f, &info);
    assert!(!plan.space.sufficient && !plan.is_clean());
    // The reserve is limited to 1 GiB.
    info.total = 1 << 42;
    assert_eq!(plan_with(&f, &info).space.reserve, 1 << 30);
}

#[test]
fn safety_warnings() {
    let mut f = Fixture::new();
    f.dst_file("a", "a");
    f.dst_file("b", "b");
    f.job.safety.max_delete_percent = 50;
    let plan = f.plan();
    assert!(plan.warnings.contains(&SafetyWarning::SourceEmpty));
    assert!(plan.warnings.contains(&SafetyWarning::ManyDeletions {
        deletions: 2,
        total: 2,
        max_percent: 50
    }));
    f.src_file("a", "a");
    assert!(f.plan().is_clean());
}

#[test]
fn missing_roots() {
    let mut f = Fixture::new();
    f.src_file("a/b", "x");
    fs::remove_dir(&f.job.target).unwrap();
    let plan = f.plan();
    assert_eq!(plan.warnings, [SafetyWarning::TargetMissing]);
    assert_eq!(lines(&plan), ["mkdir a", "copy a/b"]);
    f.apply_and_verify(&plan);

    f.job.source = f.src("missing");
    let r = plan_job(
        "x",
        &f.job,
        &PlanOptions::default(),
        &ScanControl::default(),
    );
    assert!(matches!(r, Err(PlanError::Source(_))), "{r:?}");
}

#[test]
fn names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
    write(&f.job.source.join(name), "x", T0);
    let plan = f.plan();
    assert_eq!(plan.items[0].rel_path.as_os_str(), name);
    f.apply_and_verify(&plan);
}

#[test]
fn extended_attributes() {
    use rustix::fs::{XattrFlags, setxattr};
    let mut f = Fixture::new();
    f.both("same", "x");
    f.both("differs", "x");
    let set = |p: PathBuf, v: &[u8]| setxattr(p, "user.test", v, XattrFlags::empty());
    if set(f.src("same"), b"1").is_err() {
        eprintln!("skipped: no user attributes in the temporary directory");
        return;
    }
    set(f.dst("same"), b"1").unwrap();
    set(f.src("differs"), b"1").unwrap();
    assert!(f.plan().items.is_empty(), "not compared by default");
    f.job.metadata.xattr = true;
    let plan = f.plan();
    assert_eq!(lines(&plan), ["meta differs"]);
    assert_eq!(plan.items[0].diff, DiffKind::Differs(DiffReasons::XATTR));
}

// ------------------------------------------------------------ random trees

/// Small deterministic generator (xorshift).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Creates a random tree. Few names and contents, so that the two sides overlap in all
/// possible ways. With `unique_case`, no two names in a directory differ only in case.
fn random_tree(dir: &Path, rng: &mut Rng, depth: u32, unique_case: bool) {
    for name in ["a", "a-b", "b", "c.d", "ü"] {
        let mut names = vec![name.to_owned(), name.to_uppercase()];
        if unique_case {
            names.remove(rng.below(2) as usize);
        }
        for name in names {
            let path = dir.join(name);
            match rng.below(6) {
                0 | 1 if depth > 0 => {
                    fs::create_dir(&path).unwrap();
                    random_tree(&path, rng, depth - 1, unique_case);
                    set_mtime(&path, T0 + rng.below(2) * 10);
                }
                2 | 3 => {
                    let len = rng.below(3) as usize;
                    write(&path, &"x".repeat(len), T0 + rng.below(2) * 10);
                    let mode = [0o644, 0o600][rng.below(2) as usize];
                    fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
                }
                4 => symlink(["x", "y"][rng.below(2) as usize], &path).unwrap(),
                _ => {}
            }
        }
    }
}

#[test]
fn applying_the_plan_mirrors_random_trees() {
    for seed in 1..=150 {
        let f = Fixture::new();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        random_tree(&f.job.source, &mut rng, 3, false);
        random_tree(&f.job.target, &mut rng, 3, false);
        let plan = f.plan();
        assert_eq!(plan.summary.conflict.count, 0, "seed {seed}");
        f.apply_and_verify(&plan);
        assert_same_tree(&f.job, seed);
    }
}

/// Independent of the comparison under test.
fn assert_same_tree(job: &Job, seed: u64) {
    let list = |root: &Path| -> Vec<_> {
        let r = scan(root, &Filter::all(), &ScanOptions::default()).unwrap();
        r.entries
            .into_iter()
            .map(|e| {
                let content =
                    matches!(e.kind, Kind::File).then(|| fs::read(root.join(&e.rel_path)).unwrap());
                (e.rel_path, e.kind, e.mode, e.mtime.secs, content)
            })
            // The time of a symlink is not mirrored.
            .map(|(p, k, m, t, c)| {
                let t = if k.is_symlink() { 0 } else { t };
                (p, k, m, t, c)
            })
            .collect()
    };
    assert_eq!(list(&job.source), list(&job.target), "seed {seed}");
}

/// Runs `casefold_target_inner` in a mount namespace of its own, where an unprivileged
/// user can mount a case-insensitive tmpfs. Does nothing if the system does not allow it.
#[test]
fn real_case_insensitive_target() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"mount -t tmpfs -o casefold tmpfs "$1" && mkdir "$1/ci" && chattr +F "$1/ci" || exit 77
        CASEFOLD_DIR="$1/ci" exec "$2" --exact casefold_target_inner --ignored --nocapture"#;
    let out = Command::new("unshare")
        .args(["-rm", "sh", "-c", script, "sh"])
        .arg(dir.path())
        .arg(std::env::current_exe().unwrap())
        .output();
    let Ok(out) = out else {
        eprintln!("skipped: `unshare` is not available");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(77) || text.contains("unshare failed") {
        eprintln!("skipped: no case-insensitive tmpfs: {text}");
        return;
    }
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "started by real_case_insensitive_target"]
fn casefold_target_inner() {
    let Some(root) = std::env::var_os("CASEFOLD_DIR").map(PathBuf::from) else {
        return;
    };
    let mut detected = 0;
    for seed in 1..=150 {
        let mut f = Fixture::new();
        f.job.target = root.join(format!("t{seed}"));
        fs::create_dir(&f.job.target).unwrap();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        random_tree(&f.job.source, &mut rng, 3, true);
        random_tree(&f.job.target, &mut rng, 3, true);
        detected += u32::from(TargetInfo::detect(&f.job.target).unwrap().case_insensitive);
        let plan = f.plan();
        assert_eq!(plan.summary.conflict.count, 0, "seed {seed}");
        f.apply_and_verify(&plan);
        assert_same_tree(&f.job, seed);
    }
    assert!(detected > 140, "detected {detected} times");

    // Mount points are not entered, so nothing is known about what is below them.
    let f = Fixture::new();
    f.src_file("src-mount/x", "x");
    f.both("dst-mount/x", "x");
    f.dst_file("src-mount/backup", "x");
    f.dst_file("gone/mount/x", "x");
    for p in [f.src("src-mount"), f.dst("dst-mount"), f.dst("gone/mount")] {
        let mount = Command::new("mount")
            .args(["-t", "tmpfs", "tmpfs"])
            .arg(p)
            .status();
        assert!(mount.unwrap().success());
    }
    let plan = f.plan();
    let r = |p| skip_reason(&plan, p);
    assert_eq!(plan.summary.deletions(), 0, "{:?}", plan.items);
    assert_eq!(plan.summary.copy_new.count, 0, "{:?}", plan.items);
    assert_eq!(r("src-mount/backup"), Some(SkipReason::SourceOtherFs));
    assert_eq!(r("dst-mount/x"), Some(SkipReason::TargetOtherFs));
    assert_eq!(r("gone"), Some(SkipReason::NotEmpty));
    for p in [f.src("src-mount"), f.dst("dst-mount"), f.dst("gone/mount")] {
        assert!(Command::new("umount").arg(p).status().unwrap().success());
    }

    let mut f = Fixture::new();
    f.job.target = root.join("collision");
    fs::create_dir(&f.job.target).unwrap();
    f.src_file("Foto", "1");
    f.src_file("foto", "2");
    f.dst_file("other", "x");
    assert_eq!(
        lines(&f.plan()),
        ["delete other", "conflict Foto", "conflict foto"]
    );
}

// ------------------------------------------------------------ hard links

fn ino(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().ino()
}

#[test]
fn hard_links_are_preserved() {
    let mut f = Fixture::new();
    f.job.behaviour.hardlinks = true;
    let big = "x".repeat(100_000);
    f.src_file("a/1", &big);
    fs::create_dir(f.src("b")).unwrap();
    fs::hard_link(f.src("a/1"), f.src("b/2")).unwrap();
    fs::hard_link(f.src("a/1"), f.src("c")).unwrap();
    f.src_file("single", "y");
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        [
            "mkdir a",
            "mkdir b",
            "copy a/1",
            "copy single",
            "hardlink b/2",
            "hardlink c"
        ]
    );
    // The contents are needed only once.
    assert_eq!(plan.summary.copy_new.bytes, 100_001);
    assert!(plan.space.needed < 150_000, "{:?}", plan.space);
    f.apply_and_verify(&plan);
    assert_eq!(ino(&f.dst("a/1")), ino(&f.dst("b/2")));
    assert_eq!(ino(&f.dst("a/1")), ino(&f.dst("c")));

    // Changed contents reach all names, a new name is only linked.
    write(&f.src("a/1"), "new", T0 + 100);
    fs::hard_link(f.src("a/1"), f.src("d")).unwrap();
    let plan = f.plan();
    assert_eq!(
        lines(&plan),
        ["overwrite a/1", "hardlink b/2", "hardlink c", "hardlink d"]
    );
    assert!(plan.items[1].overwrites() && !plan.items[3].overwrites());
    f.apply_and_verify(&plan);
    assert_eq!(fs::read_to_string(f.dst("c")).unwrap(), "new");

    // Metadata is changed once and without copying.
    fs::set_permissions(f.src("c"), Permissions::from_mode(0o600)).unwrap();
    let plan = f.plan();
    assert_eq!(lines(&plan), ["meta a/1"]);
    f.apply_and_verify(&plan);

    // The first name is gone; the others stay as they are.
    fs::remove_file(f.src("a/1")).unwrap();
    let plan = f.plan();
    assert_eq!(lines(&plan), ["delete a/1"]);
    f.apply_and_verify(&plan);
    assert_eq!(ino(&f.dst("b/2")), ino(&f.dst("d")));
}

#[test]
fn separate_copies_become_links() {
    let mut f = Fixture::new();
    f.src_file("a", "same");
    fs::hard_link(f.src("a"), f.src("b")).unwrap();
    // Without the option, and on targets that cannot do it, there are separate files.
    let plan = f.plan();
    assert_eq!(lines(&plan), ["copy a", "copy b"]);
    f.apply_and_verify(&plan);
    f.job.behaviour.hardlinks = true;
    let fat = TargetInfo {
        hard_links: false,
        ..TargetInfo::default()
    };
    let plan = plan_with(&f, &fat);
    assert!(plan.items.is_empty());
    assert!(matches!(
        plan.warnings[..],
        [SafetyWarning::HardLinksNotSupported { .. }]
    ));
    assert!(plan.is_clean());

    let plan = f.plan();
    assert_eq!(lines(&plan), ["hardlink b"]);
    assert_eq!(
        plan.items[0].diff,
        DiffKind::Differs(DiffReasons::HARD_LINK)
    );
    f.apply_and_verify(&plan);
    assert_eq!(ino(&f.dst("a")), ino(&f.dst("b")));
}

#[test]
fn other_names_of_a_target_file_never_change() {
    for hardlinks in [false, true] {
        let mut f = Fixture::new();
        f.job.behaviour.hardlinks = hardlinks;
        // One name each outside of the job, and one in the target.
        let outside = f.job.target.parent().unwrap().join("outside");
        for name in ["content", "mode", "linked"] {
            f.both(name, "old");
            fs::hard_link(f.dst(name), outside.with_extension(name)).unwrap();
        }
        fs::hard_link(f.src("linked"), f.src("linked2")).unwrap();
        f.dst_file("linked2", "old");
        write(&f.src("content"), "changed", T0 + 100);
        for name in ["mode", "linked"] {
            fs::set_permissions(f.src(name), Permissions::from_mode(0o600)).unwrap();
        }
        let before = ["content", "mode", "linked"].map(|n| {
            let p = outside.with_extension(n);
            let m = fs::metadata(&p).unwrap();
            (fs::read(&p).unwrap(), m.mode(), m.mtime())
        });
        f.apply_and_verify(&f.plan());
        let after = ["content", "mode", "linked"].map(|n| {
            let p = outside.with_extension(n);
            let m = fs::metadata(&p).unwrap();
            (fs::read(&p).unwrap(), m.mode(), m.mtime())
        });
        assert_eq!(before, after);
        assert_eq!(ino(&f.dst("linked")) == ino(&f.dst("linked2")), hardlinks);
    }
}

#[test]
fn shared_space_is_released_with_the_last_name() {
    let f = Fixture::new();
    f.src_file("keep", "x");
    let big = "x".repeat(1 << 20);
    f.dst_file("a", &big);
    fs::hard_link(f.dst("a"), f.dst("b")).unwrap();
    f.dst_file("c", &big);
    fs::hard_link(f.dst("c"), f.dst("../elsewhere")).unwrap();
    let plan = f.plan();
    let frees: Vec<_> = plan.items.iter().filter(|i| i.frees > 0).collect();
    assert_eq!(frees.len(), 1, "{frees:?}");
    assert_eq!(frees[0].rel_path, Path::new("b"));
}

#[test]
fn random_trees_with_hard_links() {
    let files = |root: &Path| {
        let all = ScanOptions::default();
        let scan = scan(root, &Filter::all(), &all).unwrap();
        let mut v: Vec<_> = scan
            .entries
            .into_iter()
            .filter(|e| e.kind == Kind::File)
            .collect();
        v.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        v
    };
    for seed in 1..=150 {
        let mut f = Fixture::new();
        f.job.behaviour.hardlinks = true;
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        random_tree(&f.job.source, &mut rng, 3, false);
        random_tree(&f.job.target, &mut rng, 3, false);
        for root in [&f.job.source, &f.job.target] {
            for n in 0..4 {
                let list = files(root);
                if list.is_empty() {
                    break;
                }
                let e = &list[rng.below(list.len() as u64) as usize];
                // Some names exist on both sides.
                let _ = fs::hard_link(root.join(&e.rel_path), root.join(format!("link{n}")));
            }
        }
        f.apply_and_verify(&f.plan());
        assert_same_tree(&f.job, seed);
        let (s, t) = (files(&f.job.source), files(&f.job.target));
        for (i, a) in s.iter().enumerate() {
            for (j, b) in s.iter().enumerate().skip(i) {
                assert!(
                    a.ino != b.ino || t[i].ino == t[j].ino,
                    "seed {seed}: {a:?} {b:?}"
                );
            }
        }
    }
}

#[test]
fn the_available_space_may_change() {
    let d = tempfile::tempdir().unwrap();
    let (s, t) = (d.path().join("s"), d.path().join("t"));
    for p in [&s, &t] {
        std::fs::create_dir(p).unwrap();
    }
    std::fs::write(s.join("new"), vec![1; 100_000]).unwrap();
    std::fs::write(t.join("old"), vec![1; 200_000]).unwrap();
    let job = Job::new("test", s, t);
    let mut p = plan_job("x", &job, &PlanOptions::default(), &ScanControl::default()).unwrap();
    let missing = |p: &Plan| {
        p.warnings.iter().find_map(|w| match w {
            SafetyWarning::NotEnoughSpace {
                fits_if_deleted_first,
                available,
                ..
            } => Some((*fits_if_deleted_first, *available)),
            _ => None,
        })
    };
    let enough = p.space.needed + p.space.reserve;
    p.set_available(enough - 1);
    // The old file is larger than the new one.
    assert_eq!(missing(&p), Some((true, enough - 1)));
    assert!(!p.space.sufficient);
    p.set_available(enough);
    assert_eq!(missing(&p), None);
    assert!(p.space.sufficient);
}
