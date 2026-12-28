//! Tests of the executor with temporary directories. That a run produces a mirror is
//! tested in `plan.rs`; this is about what happens when something goes wrong.

use std::fs::{self, File, FileTimes, Permissions};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use artsync_config::{
    DeleteMode, FsyncMode, Job, OnTargetFull, OwnerMode, SlowTarget, SymlinkMode, TargetDevice,
};
use artsync_core::exec::{AbortReason, Event, PauseReason};
use artsync_core::plan::{PlanError, SafetyWarning};
use artsync_core::scan::ScanControl;
use artsync_core::{
    Allow, Kind, Plan, PlanOptions, Report, RunControl, RunError, RunStatus, execute, plan_job,
};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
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
        job.safety.max_delete_percent = 100;
        Self { dir, job }
    }

    fn src(&self, rel: &str) -> PathBuf {
        self.job.source.join(rel)
    }

    fn dst(&self, rel: &str) -> PathBuf {
        self.job.target.join(rel)
    }

    fn plan_with(&self, opts: &PlanOptions) -> Plan {
        plan_job("group/test", &self.job, opts, &ScanControl::default()).unwrap()
    }

    fn plan(&self) -> Plan {
        self.plan_with(&PlanOptions::default())
    }

    fn execute(&self, plan: &Plan) -> Report {
        self.try_execute(plan, &Allow::default()).unwrap()
    }

    fn try_execute(&self, plan: &Plan, allow: &Allow) -> Result<Report, RunError> {
        execute(plan, &self.job, allow, &RunControl::default(), &|_| {})
    }

    /// The run must be refused without changing anything. Returns the reasons.
    fn refused(&self, plan: &Plan, allow: &Allow) -> String {
        let before = names(&self.job.target);
        let r = self.try_execute(plan, allow);
        assert!(matches!(r, Err(RunError::Refused(_))), "{r:?}");
        assert_eq!(before, names(&self.job.target));
        r.unwrap_err().to_string()
    }

    fn target(&self) -> Vec<String> {
        names(&self.job.target)
    }
}

fn write(path: &Path, content: impl AsRef<[u8]>, secs: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    set_mtime(path, secs);
}

fn set_mtime(path: &Path, secs: u64) {
    let t = FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
    File::open(path).unwrap().set_times(t).unwrap();
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

/// All paths below `root`, sorted.
fn names(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).into_iter().flatten() {
            let e = e.unwrap();
            let rel = e.path().strip_prefix(root).unwrap().to_owned();
            out.push(rel.to_str().unwrap().to_owned());
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            }
        }
    }
    out.sort();
    out
}

fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

// ------------------------------------------------------------ safety rules

#[test]
fn an_empty_source_never_deletes() {
    let mut f = Fixture::new();
    write(&f.dst("a/file"), "x", T0);
    assert!(f.refused(&f.plan(), &Allow::default()).contains("empty"));
    // Several shares below one directory leave empty directories when not mounted. This
    // applies even if the check is switched off.
    f.job.safety.abort_if_source_empty = false;
    fs::create_dir(f.src("share")).unwrap();
    assert!(f.refused(&f.plan(), &Allow::default()).contains("empty"));
}

#[test]
fn a_source_that_vanished_after_planning_never_deletes() {
    let f = Fixture::new();
    write(&f.src("keep"), "x", T0);
    write(&f.dst("keep"), "x", T0);
    write(&f.dst("old"), "x", T0);
    let plan = f.plan();
    fs::remove_file(f.src("keep")).unwrap();
    let r = f.execute(&plan);
    assert!(
        matches!(r.aborted, Some(AbortReason::SourceLost(_))),
        "{r:?}"
    );
    assert_eq!(f.target(), ["keep", "old"]);
}

#[test]
fn a_target_that_is_not_mounted_is_never_written_to() {
    let mut f = Fixture::new();
    write(&f.src("a"), "x", T0);
    // Not even if creating the target is allowed.
    let allow = Allow {
        create_target: true,
        ..Allow::default()
    };
    for area in ["/mnt", "/media/user", "/run/media/user"] {
        f.job.target = format!("{area}/artsync-test-not-mounted/backup").into();
        let plan = f.plan();
        assert!(
            matches!(plan.warnings[0], SafetyWarning::NotMounted { .. })
                || matches!(plan.warnings[1], SafetyWarning::NotMounted { .. }),
            "{:?}",
            plan.warnings
        );
        assert!(!plan.is_clean());
        assert!(f.refused(&plan, &allow).contains("NOT MOUNTED"));
        assert!(!f.job.target.exists());
    }
}

#[test]
fn dead_links_lead_to_the_device_that_is_not_mounted() {
    let mut f = Fixture::new();
    write(&f.src("a"), "x", T0);
    write(&f.dst("old"), "x", T0);
    let (source, target) = (f.job.source.clone(), f.job.target.clone());
    let dir = f.dir.path().to_owned();
    symlink("/media/user/artsync-test-not-mounted", dir.join("disk")).unwrap();
    symlink("disk", dir.join("chain")).unwrap();
    let allow = Allow {
        create_target: true,
        ..Allow::default()
    };
    // The link in the middle of the path, at its end, and a link to a link.
    for path in ["disk/x", "disk", "chain/x"] {
        f.job.target = dir.join(path);
        let plan = f.plan();
        assert!(!plan.is_clean(), "{path}");
        assert!(f.refused(&plan, &allow).contains("NOT MOUNTED"), "{path}");

        // Without a source, there is not even a plan.
        f.job.target = target.clone();
        f.job.source = dir.join(path);
        let r = plan_job(
            "x",
            &f.job,
            &PlanOptions::default(),
            &ScanControl::default(),
        );
        assert!(matches!(r, Err(PlanError::Source(_))), "{path}: {r:?}");
        assert!(target.join("old").exists());
        f.job.source = source.clone();
    }
    assert!(!dir.join("disk").exists());

    // A dead link that has nothing to do with a device is an ordinary missing target.
    symlink("later", dir.join("link")).unwrap();
    f.job.target = dir.join("link");
    let plan = f.plan();
    assert!(
        f.refused(&plan, &Allow::default())
            .contains("--create-target")
    );
    f.try_execute(&plan, &allow).unwrap();
    assert_eq!(names(&dir.join("later")), ["a"]);

    symlink("loop", dir.join("loop")).unwrap();
    f.job.target = dir.join("loop/x");
    let r = plan_job(
        "x",
        &f.job,
        &PlanOptions::default(),
        &ScanControl::default(),
    );
    assert!(matches!(r, Err(PlanError::TargetInfo { .. })), "{r:?}");
}

#[test]
fn a_missing_target_is_only_created_on_request() {
    let f = Fixture::new();
    write(&f.src("a"), "x", T0);
    fs::remove_dir(&f.job.target).unwrap();
    let plan = f.plan();
    assert!(
        f.refused(&plan, &Allow::default())
            .contains("--create-target")
    );
    assert!(!f.job.target.exists());
    let allow = Allow {
        create_target: true,
        ..Allow::default()
    };
    let r = f.try_execute(&plan, &allow).unwrap();
    assert_eq!(r.status(), RunStatus::Success);
    assert_eq!(f.target(), ["a"]);
}

#[test]
fn other_directories_than_the_scanned_ones_are_refused() {
    let f = Fixture::new();
    write(&f.src("a"), "x", T0);
    write(&f.dst("old"), "x", T0);
    let plan = f.plan();
    // As if something was mounted or unmounted between the question and the answer.
    fs::rename(&f.job.target, f.dir.path().join("moved")).unwrap();
    fs::create_dir(&f.job.target).unwrap();
    assert!(
        f.refused(&plan, &Allow::default())
            .contains("target is not")
    );
    fs::remove_dir(&f.job.target).unwrap();
    fs::rename(f.dir.path().join("moved"), &f.job.target).unwrap();
    fs::rename(&f.job.source, f.dir.path().join("moved")).unwrap();
    fs::create_dir(&f.job.source).unwrap();
    assert!(
        f.refused(&plan, &Allow::default())
            .contains("source is not")
    );
}

#[test]
fn a_plan_of_another_job_is_refused() {
    let mut f = Fixture::new();
    write(&f.src("a"), "x", T0);
    write(&f.dst("old"), "x", T0);
    let plan = f.plan();
    let other = f.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    // One different directory is enough.
    let job = f.job.clone();
    f.job.source = other.clone();
    assert!(f.refused(&plan, &Allow::default()).contains("another job"));
    f.job = job.clone();
    f.job.target = other;
    assert!(f.refused(&plan, &Allow::default()).contains("another job"));
    assert_eq!(names(&job.target), ["old"]);
}

#[test]
fn a_version_directory_that_is_not_mounted_is_refused() {
    let mut f = Fixture::new();
    write(&f.src("a"), "x", T0);
    write(&f.dst("old"), "x", T0);
    f.job.delete.version_dir = "/media/user/artsync-test-not-mounted/v".into();
    f.job.delete.mode = DeleteMode::Versioned;
    let reasons = f.refused(&f.plan(), &Allow::default());
    assert!(reasons.contains("version directory"), "{reasons}");
    assert!(reasons.contains("not mounted"), "{reasons}");
    // It does not matter if nothing is put there.
    f.job.delete.mode = DeleteMode::Delete;
    assert_eq!(f.execute(&f.plan()).status(), RunStatus::Success);
    assert_eq!(f.target(), ["a"]);
}

#[test]
fn many_deletions_need_the_right_number() {
    let mut f = Fixture::new();
    f.job.safety.max_delete_percent = 20;
    write(&f.src("a"), "x", T0);
    write(&f.dst("a"), "x", T0);
    write(&f.dst("b"), "x", T0);
    write(&f.dst("c"), "x", T0);
    let plan = f.plan();
    let allow = |n| Allow {
        deletions: Some(n),
        ..Allow::default()
    };
    assert!(f.refused(&plan, &Allow::default()).contains("2 of 3"));
    f.refused(&plan, &allow(1));
    f.try_execute(&plan, &allow(2)).unwrap();
    assert_eq!(f.target(), ["a"]);
}

#[test]
fn overlap_is_found_through_symlinks() {
    let mut f = Fixture::new();
    fs::create_dir(f.src("backup")).unwrap();
    let link = f.dir.path().join("link");
    symlink(f.src("backup"), &link).unwrap();
    f.job.target = link.join("new/dir");
    let r = plan_job(
        "x",
        &f.job,
        &PlanOptions::default(),
        &ScanControl::default(),
    );
    assert!(matches!(r, Err(PlanError::Overlap { .. })), "{r:?}");
}

#[test]
fn another_device_is_refused() {
    let mut f = Fixture::new();
    write(&f.src("a"), "x", T0);
    let opts = PlanOptions {
        last_target_device: Some("uuid:other".into()),
        ..PlanOptions::default()
    };
    let plan = f.plan_with(&opts);
    assert!(f.refused(&plan, &Allow::default()).contains("uuid:other"));
    let allow = Allow {
        changed_device: true,
        ..Allow::default()
    };
    f.try_execute(&plan, &allow).unwrap();

    // The device named in the job cannot be overridden.
    f.job.target_device = Some(TargetDevice {
        fs_uuid: "1234-ABCD".into(),
    });
    assert!(f.refused(&f.plan(), &allow).contains("wrong device"));
}

// ------------------------------------------------------------ errors in single entries

#[test]
fn an_unreadable_file_postpones_deletions() {
    if is_root() {
        return;
    }
    let f = Fixture::new();
    write(&f.src("locked"), "moved here", T0);
    write(&f.src("other"), "x", T0);
    chmod(&f.src("locked"), 0);
    write(&f.dst("old-place"), "moved here", T0);
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Failed);
    assert_eq!(r.failures.len(), 1, "{r:?}");
    assert_eq!(r.failures[0].rel_path, Path::new("locked"));
    assert_eq!(r.deletions_postponed, 1);
    assert_eq!(f.target(), ["old-place", "other"]);

    chmod(&f.src("locked"), 0o644);
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(f.target(), ["locked", "other"]);
}

#[test]
fn an_unreadable_directory_postpones_deletions() {
    if is_root() {
        return;
    }
    let f = Fixture::new();
    write(&f.src("locked/file"), "x", T0);
    write(&f.src("a"), "x", T0);
    write(&f.dst("old"), "x", T0);
    chmod(&f.src("locked"), 0);
    let plan = f.plan();
    let r = f.execute(&plan);
    // The permissions are mirrored; the temporary directory could not be removed.
    for p in [f.src("locked"), f.dst("locked")] {
        chmod(&p, 0o755);
    }
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, SafetyWarning::DeletionsPostponed { errors: 1, .. }))
    );
    assert_eq!((r.status(), r.deletions_postponed), (RunStatus::Failed, 1));
    assert!(f.dst("old").exists() && f.dst("a").exists());
}

#[test]
fn nothing_makes_way_for_an_unreadable_file() {
    if is_root() {
        return;
    }
    let f = Fixture::new();
    write(&f.src("x"), "now a file", T0);
    write(&f.dst("x/sub/data"), "still here", T0);
    chmod(&f.src("x"), 0);
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Failed);
    assert_eq!(f.target(), ["x", "x/sub", "x/sub/data"]);
    chmod(&f.src("x"), 0o600);
    assert_eq!(f.execute(&f.plan()).status(), RunStatus::Success);
    assert_eq!(f.target(), ["x"]);
}

#[test]
fn changes_after_planning_are_respected() {
    let f = Fixture::new();
    write(&f.src("a"), "x", T0);
    write(&f.src("new"), "from source", T0);
    write(&f.dst("back"), "x", T0);
    let plan = f.plan();
    write(&f.src("back"), "is back", T0);
    write(&f.dst("new"), "appeared", T0);
    let r = f.execute(&plan);
    assert_eq!(fs::read(f.dst("new")).unwrap(), b"appeared");
    assert!(f.dst("back").exists());
    assert_eq!(r.failures.len(), 1, "{r:?}");
    // Without the failure, the entry in the source is what prevents the deletion.
    fs::remove_file(f.dst("new")).unwrap();
    fs::remove_file(f.dst("a")).unwrap();
    let r = f.execute(&plan);
    assert_eq!(r.status(), RunStatus::Warnings, "{r:?}");
    assert!(f.dst("back").exists());
}

#[test]
fn a_file_that_became_something_else_is_not_copied() {
    let f = Fixture::new();
    for name in ["fifo", "link"] {
        write(&f.src(name), "x", T0);
    }
    let plan = f.plan();
    let secret = f.dir.path().join("secret");
    write(&secret, "outside of the source", T0);
    for name in ["fifo", "link"] {
        fs::remove_file(f.src(name)).unwrap();
    }
    symlink(&secret, f.src("link")).unwrap();
    // Opening it must not wait for somebody who writes to it.
    let ok = Command::new("mkfifo").arg(f.src("fifo")).status();
    assert!(ok.unwrap().success());
    let r = f.execute(&plan);
    assert_eq!(r.status(), RunStatus::Failed);
    assert_eq!(r.failures.len(), 2, "{r:?}");
    assert!(f.target().is_empty(), "{:?}", f.target());
}

#[test]
fn retrying_ends() {
    if is_root() {
        return;
    }
    let mut f = Fixture::new();
    f.job.behaviour.retry = 3;
    f.job.behaviour.retry_delay_s = 0;
    write(&f.src("locked"), "x", T0);
    write(&f.src("other"), "x", T0);
    chmod(&f.src("locked"), 0);
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Failed);
    assert_eq!(r.failures.len(), 1, "{r:?}");
    assert_eq!(f.target(), ["other"]);
}

#[test]
fn read_only_directories_can_be_changed_and_stay_read_only() {
    let f = Fixture::new();
    write(&f.src("ro/new"), "x", T0);
    write(&f.src("ro/sub/new"), "x", T0);
    write(&f.dst("ro/old"), "x", T0);
    write(&f.src("fresh/deep/file"), "x", T0);
    for p in [
        f.src("ro/sub"),
        f.src("ro"),
        f.src("fresh/deep"),
        f.dst("ro"),
    ] {
        set_mtime(&p, T0);
        chmod(&p, 0o555);
    }
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert!(!f.plan().summary.has_changes(), "{:?}", f.plan().items);
    for p in ["ro", "ro/sub", "fresh/deep"] {
        assert_eq!(mode(&f.dst(p)), 0o555, "{p}");
        // The temporary directory could not be removed otherwise.
        chmod(&f.dst(p), 0o755);
        chmod(&f.src(p), 0o755);
    }
}

// ------------------------------------------------------------ interruptions

#[test]
fn cancelling_in_the_middle_of_a_file_keeps_the_old_version() {
    let mut f = Fixture::new();
    f.job.behaviour.parallel_copies = 1;
    let big = vec![7u8; 200 << 20];
    write(&f.src("big"), &big, T0);
    write(&f.dst("big"), "old version", T0);
    write(&f.src("later"), "x", T0);
    write(&f.dst("surplus"), "x", T0);
    let plan = f.plan();
    let control = RunControl::default();
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            while control.bytes_done.load(Ordering::Relaxed) == 0 {
                std::hint::spin_loop();
            }
            control.cancel.store(true, Ordering::Relaxed);
        });
        execute(&plan, &f.job, &Allow::default(), &control, &|_| {}).unwrap()
    });
    let copied = control.bytes_done.load(Ordering::Relaxed);
    if copied == big.len() as u64 {
        eprintln!("skipped: the filesystem shares data instead of copying it");
        return;
    }
    assert_eq!(r.aborted, Some(AbortReason::Cancelled));
    assert_eq!(r.status(), RunStatus::Aborted);
    assert_eq!(f.target(), ["big", "surplus"], "no temporary file");
    assert_eq!(fs::read(f.dst("big")).unwrap(), b"old version");

    assert_eq!(f.execute(&f.plan()).status(), RunStatus::Success);
    assert_eq!(f.target(), ["big", "later"]);
    assert!(fs::read(f.dst("big")).unwrap() == big);
}

#[test]
fn a_file_that_changes_while_it_is_copied_is_copied_again() {
    let mut f = Fixture::new();
    f.job.behaviour.parallel_copies = 1;
    let len = 200 << 20;
    write(&f.src("big"), vec![7u8; len], T0);
    let plan = f.plan();
    let control = RunControl::default();
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            while control.bytes_done.load(Ordering::Relaxed) == 0 {
                std::hint::spin_loop();
            }
            control.pause.store(true, Ordering::Relaxed);
        });
        execute(&plan, &f.job, &Allow::default(), &control, &|e| {
            if matches!(e, Event::Paused(_)) {
                // The size stays the same, and the time is within the tolerance.
                let file = File::options().write(true).open(f.src("big")).unwrap();
                file.write_all_at(b"changed", 0).unwrap();
                set_mtime(&f.src("big"), T0 + 1);
                control.pause.store(false, Ordering::Relaxed);
            }
        })
        .unwrap()
    });
    if r.warnings.is_empty() && fs::read(f.dst("big")).unwrap().starts_with(b"\x07") {
        let shared = File::create(f.dir.path().join("clone")).unwrap();
        if rustix::fs::ioctl_ficlone(&shared, File::open(f.src("big")).unwrap()).is_ok() {
            eprintln!("skipped: the filesystem shares data instead of copying it");
            return;
        }
    }
    assert_eq!(r.status(), RunStatus::Warnings, "{r:?}");
    assert!(r.warnings[0].message.contains("changed while"), "{r:?}");
    // Neither the tolerance nor a time shift by whole hours may hide the difference.
    let time = fs::metadata(f.dst("big")).unwrap().mtime();
    assert_eq!(T0 as i64 - time, 36 * 3600 + 1800);

    let r = f.execute(&f.plan());
    assert_eq!((r.status(), r.verified), (RunStatus::Success, 0), "{r:?}");
    assert!(fs::read(f.dst("big")).unwrap() == fs::read(f.src("big")).unwrap());
    assert!(!f.plan().summary.has_changes());
}

#[test]
fn directories_are_read_only_again_after_cancelling() {
    let mut f = Fixture::new();
    f.job.behaviour.parallel_copies = 1;
    write(&f.src("a-old/file"), "x", T0);
    write(&f.src("b-new/file"), "x", T0);
    fs::create_dir(f.dst("a-old")).unwrap();
    for p in [f.src("a-old"), f.src("b-new"), f.dst("a-old")] {
        chmod(&p, 0o555);
    }
    let plan = f.plan();
    let control = RunControl::default();
    let r = execute(&plan, &f.job, &Allow::default(), &control, &|e| {
        if matches!(e, Event::Done(i) if i.kind == Kind::File) {
            control.cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    let modes = [mode(&f.dst("a-old")), mode(&f.dst("b-new"))];
    let found = f.target();
    // The temporary directory could not be removed otherwise.
    for p in ["a-old", "b-new"] {
        chmod(&f.src(p), 0o755);
        chmod(&f.dst(p), 0o755);
    }
    assert_eq!(r.aborted, Some(AbortReason::Cancelled));
    assert_eq!(found, ["a-old", "a-old/file", "b-new"]);
    assert_eq!(modes, [0o555, 0o555]);
}

#[test]
fn leftovers_of_a_killed_run_are_removed() {
    let f = Fixture::new();
    write(&f.src("d/a"), "x", T0);
    write(&f.dst("d/.artsync-tmp-0123456789abcdef"), "half", T0);
    write(&f.dst("gone/.artsync-tmp-0123456789abcdee"), "half", T0);
    // Not a name artsync uses: an ordinary surplus file.
    write(&f.dst("d/.artsync-tmp-mine"), "x", T0);
    // The source may itself be the target of another job.
    write(&f.src("d/.artsync-tmp-00000000000000aa"), "half", T0);
    let plan = f.plan();
    assert_eq!(plan.temp_files.len(), 2);
    assert_eq!(plan.summary.delete_file.count, 1);
    let r = f.execute(&plan);
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(f.target(), ["d", "d/a"]);
}

/// Runs a test of this file in a mount namespace with a tmpfs of 1 MiB.
fn in_small_filesystem(test: &str) {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"mount -t tmpfs -o size=1m tmpfs "$1" || exit 77
        SMALL_DIR="$1" exec "$2" --exact "$3" --ignored --nocapture"#;
    let out = Command::new("unshare")
        .args(["-rm", "sh", "-c", script, "sh"])
        .arg(dir.path())
        .arg(std::env::current_exe().unwrap())
        .arg(test)
        .output();
    let Ok(out) = out else {
        eprintln!("skipped: `unshare` is not available");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(77) || text.contains("unshare failed") {
        eprintln!("skipped: no mount namespace: {text}");
        return;
    }
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
fn full_target() {
    in_small_filesystem("full_target_inner");
}

#[test]
#[ignore = "started by full_target"]
fn full_target_inner() {
    let Some(dir) = std::env::var_os("SMALL_DIR").map(PathBuf::from) else {
        return;
    };
    let mut f = Fixture::new();
    f.job.target = dir;
    f.job.behaviour.parallel_copies = 1;
    write(&f.dst("surplus"), vec![1u8; 700 << 10], T0);
    write(&f.dst("b"), "old version", T0);
    write(&f.src("a"), "small", T0);
    write(&f.src("b"), vec![2u8; 600 << 10], T0);
    write(&f.src("c"), "x", T0);

    // Known in advance: refused, with a hint at what would help.
    let mut plan = f.plan();
    assert!(
        f.refused(&plan, &Allow::default())
            .contains("--delete-first")
    );

    // Unexpectedly full during the run, e.g. because of another program.
    plan.warnings.clear();
    let r = f.execute(&plan);
    assert_eq!(r.aborted, Some(AbortReason::TargetFull), "{r:?}");
    assert_eq!(f.target(), ["a", "b", "surplus"]);
    assert_eq!(fs::read(f.dst("b")).unwrap(), b"old version");

    let first = PlanOptions {
        delete_first: true,
        ..PlanOptions::default()
    };
    let r = f.execute(&f.plan_with(&first));
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(f.target(), ["a", "b", "c"]);
    assert_eq!(fs::metadata(f.dst("b")).unwrap().len(), 600 << 10);

    // Read-only from one moment to the next, as after an error of the device.
    write(&f.src("d"), "x", T0);
    let plan = f.plan();
    let ok = Command::new("mount")
        .args(["-o", "remount,bind,ro"])
        .arg(&f.job.target)
        .status();
    assert!(ok.unwrap().success());
    let r = f.execute(&plan);
    assert!(
        matches!(r.aborted, Some(AbortReason::TargetLost(_))),
        "{r:?}"
    );
}

// ------------------------------------------------------------ contents and metadata

#[test]
fn large_and_sparse_files() {
    for fsync in [FsyncMode::PerFile, FsyncMode::EndOfRun, FsyncMode::Off] {
        let mut f = Fixture::new();
        f.job.behaviour.fsync = fsync;
        // Larger than a chunk and not a multiple of it.
        let data: Vec<u8> = (0..(17usize << 20) + 123)
            .map(|i| (i / 251) as u8)
            .collect();
        write(&f.src("large"), &data, T0);
        write(&f.src("empty"), "", T0);
        let s = File::create(f.src("sparse")).unwrap();
        s.set_len(50 << 20).unwrap();
        s.write_all_at(b"middle", 20 << 20).unwrap();
        drop(s);
        let r = f.execute(&f.plan());
        assert_eq!(r.status(), RunStatus::Success, "{r:?}");
        assert!(fs::read(f.dst("large")).unwrap() == data);
        assert_eq!(fs::read(f.dst("empty")).unwrap(), b"");
        let copy = fs::read(f.dst("sparse")).unwrap();
        assert!(copy == fs::read(f.src("sparse")).unwrap());
        let blocks = |p| fs::metadata(p).unwrap().blocks();
        if blocks(f.src("sparse")) < 1000 {
            assert!(blocks(f.dst("sparse")) < 1000, "holes are kept");
        }
        assert!(!f.plan().summary.has_changes());
    }
}

#[test]
fn metadata_options() {
    let mut f = Fixture::new();
    write(&f.src("a"), "new contents", T0);
    write(&f.dst("a"), "old", T0);
    write(&f.src("b"), "x", T0);
    chmod(&f.src("a"), 0o640);
    chmod(&f.src("b"), 0o640);
    chmod(&f.dst("a"), 0o604);
    f.job.metadata.mode = false;
    f.job.metadata.times = false;
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(mode(&f.dst("a")), 0o604, "kept");
    assert_ne!(mode(&f.dst("b")), 0o600, "readable according to the umask");
    // The comparison depends on the times of files.
    assert!(!f.plan().summary.has_changes(), "{:?}", f.plan().items);

    f.job.metadata.mode = true;
    let r = f.execute(&f.plan());
    assert_eq!(r.done.update_meta.count, 2, "{r:?}");
    assert_eq!(mode(&f.dst("a")), 0o640);
}

#[test]
fn permissions_of_directories() {
    for times in [true, false] {
        let mut f = Fixture::new();
        f.job.metadata.times = times;
        write(&f.src("there/a"), "x", T0);
        write(&f.dst("there/a"), "x", T0);
        write(&f.src("new/a"), "x", T0);
        chmod(&f.src("there"), 0o750);
        chmod(&f.dst("there"), 0o705);
        // Needs write access until the file is in it.
        chmod(&f.src("new"), 0o550);
        let r = f.execute(&f.plan());
        let modes = [mode(&f.dst("there")), mode(&f.dst("new"))];
        // The temporary directory could not be removed otherwise.
        chmod(&f.src("new"), 0o755);
        chmod(&f.dst("new"), 0o755);
        assert_eq!(r.status(), RunStatus::Success, "{r:?}");
        assert_eq!(modes, [0o750, 0o550], "times: {times}");
    }
}

#[test]
fn owners_that_cannot_be_set() {
    let foreign = Path::new("/etc/passwd");
    if is_root() || fs::metadata(foreign).unwrap().uid() != 0 {
        eprintln!("skipped: needs a file of another user");
        return;
    }
    for owner in [OwnerMode::Never, OwnerMode::IfPossible, OwnerMode::Always] {
        let mut f = Fixture::new();
        f.job.metadata.owner = owner;
        write(&f.src("mine"), "x", T0);
        let r = f.execute(&f.plan());
        assert_eq!(r.status(), RunStatus::Success, "{r:?}");
        assert!(!r.owner_skipped);

        // The only way to a file of somebody else in the source without being root.
        f.job.behaviour.symlinks = SymlinkMode::Follow;
        symlink(foreign, f.src("foreign")).unwrap();
        let r = f.execute(&f.plan());
        assert_eq!(r.owner_skipped, owner == OwnerMode::IfPossible, "{owner:?}");
        if owner == OwnerMode::Always {
            assert_eq!(r.status(), RunStatus::Failed);
            assert_eq!(r.failures.len(), 1, "{r:?}");
            assert!(r.failures[0].message.contains("setting the owner"));
        } else {
            assert_eq!(r.status(), RunStatus::Success, "{r:?}");
        }
        // The contents are copied in any case.
        assert!(fs::read(f.dst("foreign")).unwrap() == fs::read(foreign).unwrap());
    }
}

#[test]
fn own_groups_are_kept() {
    let mine = rustix::process::getegid();
    let groups = rustix::process::getgroups().unwrap();
    let Some(group) = groups.into_iter().find(|g| *g != mine) else {
        eprintln!("skipped: the user is only in one group");
        return;
    };
    let group = group.as_raw();
    for owner in [OwnerMode::Never, OwnerMode::IfPossible, OwnerMode::Always] {
        let mut f = Fixture::new();
        f.job.metadata.owner = owner;
        write(&f.src("a"), "x", T0);
        std::os::unix::fs::chown(f.src("a"), None, Some(group)).unwrap();
        let r = f.execute(&f.plan());
        assert_eq!(r.status(), RunStatus::Success, "{r:?}");
        let kept = fs::metadata(f.dst("a")).unwrap().gid() == group;
        assert_eq!(kept, owner != OwnerMode::Never, "{owner:?}");
    }
}

#[test]
fn extended_attributes_are_copied() {
    use rustix::fs::{XattrFlags, getxattr, setxattr};
    let mut f = Fixture::new();
    f.job.metadata.xattr = true;
    write(&f.src("new"), "x", T0);
    write(&f.src("same"), "x", T0);
    write(&f.dst("same"), "x", T0);
    let set = |p: PathBuf, n: &str| setxattr(p, n, b"1", XattrFlags::empty());
    if set(f.src("new"), "user.a").is_err() {
        eprintln!("skipped: no user attributes in the temporary directory");
        return;
    }
    set(f.src("same"), "user.a").unwrap();
    set(f.dst("same"), "user.surplus").unwrap();
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert!(!f.plan().summary.has_changes(), "{:?}", f.plan().items);
    let mut buf = [0u8; 8];
    assert_eq!(getxattr(f.dst("new"), "user.a", &mut buf[..]), Ok(1));
}

// ------------------------------------------------------------ versions

/// Paths in the version directory of the only run.
fn versions_of_single_run(dir: &Path) -> (PathBuf, Vec<String>) {
    let runs: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    (runs[0].path(), names(&runs[0].path()))
}

fn versioned() -> Fixture {
    let mut f = Fixture::new();
    f.job.delete.mode = DeleteMode::Versioned;
    f.job.delete.version_overwritten = true;
    write(&f.src("changed"), "new", T0 + 100);
    write(&f.dst("changed"), "old!", T0);
    write(&f.dst("gone/sub/file"), "deleted", T0);
    symlink("nowhere", f.dst("gone/link")).unwrap();
    // Changes its type.
    write(&f.src("x"), "file", T0);
    write(&f.dst("x/inner"), "dir", T0);
    f
}

const VERSIONS: [&str; 7] = [
    "changed",
    "gone",
    "gone/link",
    "gone/sub",
    "gone/sub/file",
    "x",
    "x/inner",
];

#[test]
fn versions_in_the_target() {
    let f = versioned();
    // Expired, and a directory that artsync did not create.
    write(
        &f.dst(".artsync-versions/2020-01-01_000000-000000001/f"),
        "x",
        T0,
    );
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    let (dir, found) = versions_of_single_run(&f.dst(".artsync-versions"));
    assert_eq!(found, VERSIONS);
    assert_eq!(fs::read(dir.join("changed")).unwrap(), b"old!");
    assert_eq!(fs::read(f.dst("changed")).unwrap(), b"new");
    assert_eq!(fs::read(f.dst("x")).unwrap(), b"file");
    assert!(!f.dst("gone").exists());
    assert!(!f.plan().summary.has_changes(), "{:?}", f.plan().items);
}

#[test]
fn versions_that_are_not_ours_or_not_expired_stay() {
    let f = versioned();
    let recent = (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * 29))
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d_%H%M%S-000000001")
        .to_string();
    for name in ["2020-01-01", "2020-01-01_000000", "notes", &recent] {
        write(&f.dst(&format!(".artsync-versions/{name}/f")), "x", T0);
    }
    f.execute(&f.plan());
    assert_eq!(fs::read_dir(f.dst(".artsync-versions")).unwrap().count(), 5);
}

#[test]
fn versions_on_another_filesystem() {
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let mut f = versioned();
    f.job.delete.version_dir = other.path().join("v");
    let r = f.execute(&f.plan());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    let (dir, found) = versions_of_single_run(&other.path().join("v/group_test"));
    assert_eq!(found, VERSIONS);
    let old = fs::metadata(dir.join("gone/sub/file")).unwrap();
    assert_eq!(old.mtime(), T0 as i64);
    assert_eq!(f.target(), ["changed", "x"]);
}

// ------------------------------------------------------------ hard links

#[test]
fn links_to_a_file_that_could_not_be_copied() {
    if is_root() {
        return;
    }
    let mut f = Fixture::new();
    f.job.behaviour.hardlinks = true;
    write(&f.src("a"), "new contents", T0 + 100);
    fs::hard_link(f.src("a"), f.src("b")).unwrap();
    write(&f.dst("a"), "old", T0);
    write(&f.dst("b"), "older", T0);
    write(&f.dst("surplus"), "x", T0);
    let plan = f.plan();
    chmod(&f.src("a"), 0);
    let r = f.execute(&plan);
    assert_eq!(r.failures.len(), 2, "{r:?}");
    assert!(
        r.failures[1]
            .message
            .contains("linked to a, which could not")
    );
    // Nothing old was linked, nothing deleted.
    assert_eq!(fs::read_to_string(f.dst("b")).unwrap(), "older");
    assert_eq!(f.target(), ["a", "b", "surplus"]);
}

#[test]
fn a_link_that_was_replaced_after_planning_is_copied() {
    let mut f = Fixture::new();
    f.job.behaviour.hardlinks = true;
    write(&f.src("a"), "one", T0);
    fs::hard_link(f.src("a"), f.src("b")).unwrap();
    let plan = f.plan();
    fs::remove_file(f.src("b")).unwrap();
    write(&f.src("b"), "two", T0);
    let r = f.execute(&plan);
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(fs::read_to_string(f.dst("a")).unwrap(), "one");
    assert_eq!(fs::read_to_string(f.dst("b")).unwrap(), "two");
}

// ------------------------------------------------------------ pause

#[test]
fn pausing_and_continuing() {
    let f = Fixture::new();
    for i in 0..20 {
        write(&f.src(&format!("f{i}")), vec![1u8; 100_000], T0);
    }
    let plan = f.plan();
    let control = RunControl::default();
    control.pause.store(true, Ordering::Relaxed);
    let events = std::sync::Mutex::new(Vec::new());
    let r = std::thread::scope(|s| {
        let run = s.spawn(|| {
            execute(&plan, &f.job, &Allow::default(), &control, &|e| match e {
                Event::Paused(why) => events.lock().unwrap().push(why.to_string()),
                Event::Resumed => events.lock().unwrap().push("resumed".into()),
                _ => {}
            })
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.target().is_empty(), "nothing happens during a pause");
        control.pause.store(false, Ordering::Relaxed);
        run.join().unwrap().unwrap()
    });
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(f.target().len(), 20);
    assert!(r.paused >= Duration::from_millis(200) && r.paused <= r.duration);
    assert_eq!(
        events.into_inner().unwrap(),
        ["paused by the user", "resumed"]
    );
}

#[test]
fn a_paused_run_can_be_cancelled() {
    let f = Fixture::new();
    write(&f.src("a"), "x", T0);
    let plan = f.plan();
    let control = RunControl::default();
    control.pause.store(true, Ordering::Relaxed);
    let r = execute(&plan, &f.job, &Allow::default(), &control, &|e| {
        if matches!(e, Event::Paused(_)) {
            control.cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(r.aborted, Some(AbortReason::Cancelled));
    assert!(f.target().is_empty());
}

#[test]
fn waiting_for_space() {
    in_small_filesystem("waiting_for_space_inner");
}

#[test]
#[ignore = "started by waiting_for_space"]
fn waiting_for_space_inner() {
    let Some(dir) = std::env::var_os("SMALL_DIR").map(PathBuf::from) else {
        return;
    };
    let mut f = Fixture::new();
    f.job.target = dir;
    write(&f.dst("surplus"), vec![1u8; 700 << 10], T0);
    write(&f.src("b"), vec![2u8; 600 << 10], T0);
    write(&f.src("c"), vec![2u8; 200 << 10], T0);
    let mut plan = f.plan();
    plan.warnings.clear();
    let attended = || RunControl {
        attended: true,
        ..RunControl::default()
    };

    // The user gives up.
    let control = attended();
    let r = execute(&plan, &f.job, &Allow::default(), &control, &|e| {
        if matches!(e, Event::Paused(PauseReason::TargetFull { .. })) {
            control.cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(r.aborted, Some(AbortReason::TargetFull), "{r:?}");
    assert!(!f.target().iter().any(|n| n.contains("tmp")));

    // The job does not want to wait.
    let _ = fs::remove_file(f.dst("c"));
    f.job.behaviour.on_target_full = OnTargetFull::Abort;
    let r = execute(&plan, &f.job, &Allow::default(), &attended(), &|_| {}).unwrap();
    assert_eq!(r.aborted, Some(AbortReason::TargetFull), "{r:?}");

    // The user makes room.
    let _ = fs::remove_file(f.dst("c"));
    f.job.behaviour.on_target_full = OnTargetFull::Pause;
    let control = attended();
    let r = execute(&plan, &f.job, &Allow::default(), &control, &|e| {
        if matches!(e, Event::Paused(PauseReason::TargetFull { .. })) {
            let _ = fs::remove_file(f.dst("surplus"));
            control.pause.store(false, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    assert_eq!(f.target(), ["b", "c"]);
}

// ------------------------------------------------------------ slow targets

#[test]
fn slow_targets_get_the_same_contents() {
    for mode in [SlowTarget::Bounded, SlowTarget::Smr, SlowTarget::Auto] {
        let mut f = Fixture::new();
        f.job.behaviour.slow_target = mode;
        f.job.behaviour.slow_block_mib = 1;
        let data: Vec<u8> = (0..(5 << 20) + 123u32).map(|i| (i % 251) as u8).collect();
        write(&f.src("a-old"), &data, T0);
        write(&f.dst("a-old"), "x", T0);
        write(&f.src("b-exact"), &data[..2 << 20], T0);
        write(&f.src("c-empty"), "", T0);
        for i in 0..30 {
            write(&f.src(&format!("small/{i}")), &data[i..100_000], T0);
        }
        let sparse = File::create(f.src("d-sparse")).unwrap();
        sparse.write_all_at(&data[..3 << 20], 7 << 20).unwrap();
        sparse.set_len(20 << 20).unwrap();
        let plan = f.plan();
        let mut copies = plan.items.iter().filter(|i| i.kind == Kind::File);
        let last = copies.next_back().unwrap();
        // New files first; within them, the order of the directories.
        let overwrite_last = last.rel_path == Path::new("a-old");
        assert_eq!(overwrite_last, mode == SlowTarget::Smr, "{last:?}");
        let r = f.execute(&plan);
        assert_eq!(r.status(), RunStatus::Success, "{r:?}");
        assert_eq!(names(&f.job.source), f.target());
        for n in f.target() {
            if f.src(&n).is_file() {
                assert!(fs::read(f.src(&n)).unwrap() == fs::read(f.dst(&n)).unwrap());
            }
        }
        assert!(!f.plan().summary.has_changes());
    }
}

#[test]
fn entries_that_are_skipped_are_not_touched() {
    let mut f = Fixture::new();
    // The time of a directory has to be set, too, which happens at the end.
    write(&f.src("dir/new"), "1", T0);
    write(&f.dst("dir/old"), "1", T0);
    write(&f.src("same-size"), "aaa", T0 + 500);
    write(&f.dst("same-size"), "bbb", T0);
    write(&f.src("conflict/file"), "1", T0 + 500);
    write(&f.dst("conflict"), "a file", T0);
    f.job.delete.mode = DeleteMode::Never;
    let mut plan = f.plan();
    let left_out = |i: &artsync_core::PlanItem| i.rel_path == Path::new("same-size");
    plan.leave_out(&plan.items.iter().map(left_out).collect::<Vec<_>>());
    let r = f.execute(&plan);
    // The user has to decide about the conflict, so this is not a success.
    assert_eq!((r.failures.len(), r.conflicts), (0, 1), "{r:?}");
    assert_eq!(r.status(), RunStatus::Failed);
    for name in ["same-size", "conflict"] {
        assert_eq!(fs::metadata(f.dst(name)).unwrap().mtime(), T0 as i64);
    }
    assert!(f.dst("dir/new").exists());
    // It is still recognized as different.
    let next = f.plan();
    assert!(next.items.iter().any(left_out));
}
