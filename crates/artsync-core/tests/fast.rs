//! Fast mode: runs that do not scan the target must do the same as runs that do.

use std::fs::{self, File, FileTimes};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use artsync_config::{DeleteMode, FsyncMode, Job};
use artsync_core::saved::{self, TargetScan};
use artsync_core::scan::ScanControl;
use artsync_core::{
    Action, Allow, Filter, Plan, PlanOptions, Report, RunControl, RunStatus, ScanOptions, execute,
    plan_job, scan,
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
        let (s, t) = (dir.path().join("s"), dir.path().join("t"));
        fs::create_dir(&s).unwrap();
        fs::create_dir(&t).unwrap();
        let mut job = Job::new("test", s, t);
        job.safety.max_delete_percent = 100;
        job.behaviour.fast_mode = true;
        Self { dir, job }
    }

    /// With some files and directories, after a complete run.
    fn mirrored(change: impl FnOnce(&mut Job)) -> Self {
        let mut f = Self::new();
        change(&mut f.job);
        for n in ["a", "d/x", "d/y", "e/f/z"] {
            write(&f.src(n), n, T0);
        }
        f.run();
        f
    }

    fn src(&self, rel: &str) -> PathBuf {
        self.job.source.join(rel)
    }

    fn dst(&self, rel: &str) -> PathBuf {
        self.job.target.join(rel)
    }

    fn states(&self) -> PathBuf {
        self.dir.path().join("states")
    }

    fn file(&self) -> PathBuf {
        self.states()
            .join(saved::file_name("g/j", Path::new("/j.json")))
    }

    fn plan_as(&self, full_scan: bool) -> Plan {
        let opts = PlanOptions {
            saved_target: Some(self.file()),
            full_scan,
            ..PlanOptions::default()
        };
        plan_job("g/j", &self.job, &opts, &ScanControl::default()).unwrap()
    }

    fn plan(&self) -> Plan {
        self.plan_as(false)
    }

    fn execute(&self, plan: &Plan) -> Report {
        saved::discard(&self.states(), &self.job.target).unwrap();
        let control = RunControl::default();
        execute(plan, &self.job, &Allow::default(), &control, &|_| {}).unwrap()
    }

    /// As the program does it.
    fn run(&self) -> (Plan, Report) {
        let plan = self.plan();
        let r = self.execute(&plan);
        let _ = saved::save(&self.file(), &plan, &self.job, &r);
        (plan, r)
    }

    /// Why the target was scanned.
    fn full(&self) -> String {
        match self.plan().target_scan {
            TargetScan::FullBecause(why) => why,
            s => panic!("{s:?}"),
        }
    }

    fn assert_mirror(&self) {
        let all = |root: &Path| -> Vec<_> {
            let s = scan(root, &Filter::all(), &ScanOptions::default()).unwrap();
            let entry = |e: artsync_core::Entry| (e.rel_path, e.kind, e.size, e.mode);
            s.entries.into_iter().map(entry).collect()
        };
        assert_eq!(all(&self.job.source), all(&self.job.target));
    }
}

fn is_fast(p: &Plan) -> bool {
    matches!(p.target_scan, TargetScan::Saved { .. })
}

fn write(path: &Path, content: &str, secs: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    set_mtime(path, secs);
}

fn set_mtime(path: &Path, secs: u64) {
    let t = FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
    File::open(path).unwrap().set_times(t).unwrap();
}

#[test]
fn the_second_run_does_not_scan() {
    let f = Fixture::mirrored(|_| {});
    assert!(is_fast(&f.plan()) && !f.plan().summary.has_changes());
    assert!(!is_fast(&f.plan_as(true)));
    write(&f.src("d/new"), "1", T0);
    write(&f.src("a"), "other", T0 + 10);
    fs::remove_dir_all(f.src("e")).unwrap();
    let (p, r) = f.run();
    assert!(is_fast(&p));
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    f.assert_mirror();
    assert!(is_fast(&f.plan()) && !f.plan().summary.has_changes());
}

/// Every plan in fast mode must be the one that a complete scan leads to.
#[test]
fn random_changes() {
    let mut fast = 0;
    for seed in 1..=120_u64 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        let mut f = Fixture::new();
        f.job.behaviour.hardlinks = seed % 2 == 0;
        f.job.metadata.times = seed % 3 != 0;
        if seed % 5 == 0 {
            f.job.delete.mode = DeleteMode::Versioned;
            f.job.delete.version_overwritten = true;
        }
        // An empty source is refused.
        write(&f.src("always"), "1", T0);
        for round in 0..6 {
            for _ in 0..6 {
                change(&f.job.source, &mut rng);
            }
            let (p, full) = (f.plan(), f.plan_as(true));
            assert_eq!(p.items, full.items, "seed {seed}, round {round}");
            let space = |p: &Plan| (p.space.needed, p.space.change);
            assert_eq!(space(&p), space(&full));
            assert!(full.deviations.is_empty(), "{:?}", full.deviations);
            fast += u32::from(is_fast(&p));
            assert!(round == 0 || is_fast(&p), "{:?}", p.target_scan);
            let (_, r) = f.run();
            assert_eq!(r.status(), RunStatus::Success, "{r:?}");
            if f.job.delete.mode == DeleteMode::Delete {
                f.assert_mirror();
            }
        }
    }
    assert_eq!(fast, 600);
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// One random change to an entry of the source.
fn change(root: &Path, rng: &mut Rng) {
    let mut path = root.to_owned();
    for _ in 0..=rng.below(3) {
        path.push(["a", "a-b", "b", "ü"][rng.below(4) as usize]);
    }
    if fs::create_dir_all(path.parent().unwrap()).is_err() {
        return;
    }
    let kind = rng.below(7);
    if kind != 6 {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir_all(&path);
    }
    match kind {
        0 | 1 => write(&path, &"x".repeat(rng.below(4) as usize), T0 + kind * 10),
        2 => symlink(["x", "y"][rng.below(2) as usize], &path).unwrap(),
        3 => fs::create_dir(&path).unwrap(),
        4 => {
            let other = root.join(["a", "a-b", "b", "ü"][rng.below(4) as usize]);
            if other.is_file() {
                let _ = fs::hard_link(other, &path);
            }
        }
        6 if path.is_file() => {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        _ => {}
    }
}

#[test]
fn every_nth_run_scans() {
    let f = Fixture::mirrored(|j| j.behaviour.full_scan_every = 3);
    let fast: Vec<bool> = (0..7).map(|_| is_fast(&f.run().0)).collect();
    assert_eq!(fast, [true, true, false, true, true, false, true]);
    let f = Fixture::mirrored(|j| j.behaviour.full_scan_every = 1);
    assert!(f.full().contains("due"));
}

#[test]
fn a_complete_scan_reports_and_repairs_changes_by_others() {
    let mut f = Fixture::mirrored(|_| {});
    // More entries than are looked at every time.
    for i in 0..500 {
        write(&f.src(&format!("many/{i:03}")), "x", T0);
    }
    f.run();
    let victim = (0..500).map(|i| format!("many/{i:03}")).find(|n| {
        fs::write(f.dst(n), "damaged").unwrap();
        let fast = is_fast(&f.plan());
        if !fast {
            write(&f.dst(n), "x", T0);
        }
        fast
    });
    let victim = victim.unwrap();
    assert!(!f.plan().summary.has_changes(), "not noticed yet");
    f.job.behaviour.full_scan_every = 1;
    let (p, r) = f.run();
    assert_eq!(p.deviations, [Path::new(&victim)]);
    assert_eq!(r.status(), RunStatus::Warnings);
    assert!(r.warnings[0].to_string().contains(&victim), "{r:?}");
    f.assert_mirror();
}

#[test]
fn what_is_to_be_changed_is_checked_first() {
    // Each of these would lead to a wrong action if the state was trusted.
    type Change = fn(&Fixture);
    let cases: [(&str, Change); 5] = [
        ("deleted by someone else", |f| {
            fs::remove_file(f.src("d/x")).unwrap();
            fs::remove_file(f.dst("d/x")).unwrap();
        }),
        ("newer than the state", |f| {
            fs::remove_file(f.src("d/x")).unwrap();
            fs::write(f.dst("d/x"), "important").unwrap();
        }),
        ("exists already", |f| {
            write(&f.src("d/new"), "1", T0);
            write(&f.dst("d/new"), "2", T0);
        }),
        ("something else in the directory", |f| {
            fs::remove_dir_all(f.src("e")).unwrap();
            write(&f.dst("e/f/unknown"), "2", T0);
        }),
        ("another name of the file", |f| {
            fs::set_permissions(f.src("d/x"), fs::Permissions::from_mode(0o600)).unwrap();
            fs::hard_link(f.dst("d/x"), f.dir.path().join("elsewhere")).unwrap();
        }),
    ];
    for (name, change) in cases {
        let f = Fixture::mirrored(|_| {});
        change(&f);
        assert!(f.full().contains("changed since"), "{name}");
        let (p, r) = f.run();
        assert!(!p.deviations.is_empty(), "{name}");
        assert_eq!(r.status(), RunStatus::Warnings, "{name}: {r:?}");
        f.assert_mirror();
        assert!(is_fast(&f.plan()), "{name}");
    }
}

#[test]
fn another_or_an_emptied_target() {
    let f = Fixture::mirrored(|_| {});
    fs::remove_dir_all(f.dst("")).unwrap();
    fs::create_dir(f.dst("")).unwrap();
    assert!(f.full().contains("changed since"));
    assert_eq!(f.plan().summary.copy_new.count, 4);
    fs::remove_dir(f.dst("")).unwrap();
    assert!(f.full().contains("missing"));
}

#[test]
fn a_changed_job_scans() {
    let changes: [fn(&mut Job); 4] = [
        |j| j.filter.exclude.push("d".into()),
        |j| j.behaviour.hardlinks = true,
        |j| j.source = j.source.join("d"),
        |j| j.metadata.mode = false,
    ];
    for c in changes {
        let mut f = Fixture::mirrored(|_| {});
        c(&mut f.job);
        assert!(f.full().contains("job was changed"));
    }
    // These have nothing to do with the target.
    let mut f = Fixture::mirrored(|_| {});
    f.job.name = "other".into();
    f.job.behaviour.full_scan_every = 5;
    f.job.hooks.pre.push("true".into());
    assert!(is_fast(&f.plan()));
}

#[test]
fn no_state_after_a_bad_run() {
    let f = Fixture::mirrored(|_| {});
    let plan = f.plan();
    // Interrupted: nothing is left from before, either.
    f.execute(&plan);
    assert!(!f.file().exists());

    let f = Fixture::mirrored(|_| {});
    write(&f.src("new"), "1", T0);
    let plan = f.plan();
    fs::remove_file(f.src("new")).unwrap();
    let r = f.execute(&plan);
    assert_eq!(r.status(), RunStatus::Failed);
    assert!(saved::save(&f.file(), &plan, &f.job, &r).is_err());
    assert!(f.full().contains("no saved state"));
}

#[test]
fn a_damaged_state_is_not_used() {
    let f = Fixture::mirrored(|_| {});
    let mut data = fs::read(f.file()).unwrap();
    assert_eq!(fs::metadata(f.file()).unwrap().mode() & 0o777, 0o600);
    let n = data.len() / 2;
    data[n] ^= 1;
    fs::write(f.file(), data).unwrap();
    assert!(f.full().contains("cannot be used"));
}

#[test]
fn unsuitable_jobs_always_scan() {
    let changes: [fn(&mut Job); 3] = [
        |j| j.behaviour.fsync = FsyncMode::Off,
        |j| j.metadata.xattr = true,
        |j| j.metadata.acl = true,
    ];
    for c in changes {
        let f = Fixture::mirrored(c);
        assert!(!f.file().exists());
        assert!(!is_fast(&f.plan()));
    }
    let f = Fixture::mirrored(|j| j.behaviour.fast_mode = false);
    assert_eq!(f.plan().target_scan, TargetScan::Full);
}

#[test]
fn excluded_entries_are_kept() {
    let f = Fixture::new();
    let mut f = f;
    f.job.filter.exclude.push("*.keep".into());
    write(&f.src("d/a"), "1", T0);
    write(&f.dst("d/b.keep"), "2", T0);
    f.run();
    fs::remove_dir_all(f.src("d")).unwrap();
    write(&f.src("z"), "1", T0);
    let (p, _) = f.run();
    assert!(is_fast(&p));
    let skipped = |i: &&artsync_core::PlanItem| matches!(i.action, Action::Skip(_));
    assert!(p.items.iter().any(|i| skipped(&i)));
    assert!(f.dst("d/b.keep").exists() && !f.dst("d/a").exists());
}

#[test]
fn changes_of_names_need_a_scan() {
    let f = Fixture::mirrored(|_| {});
    fs::rename(f.src("a"), f.src("A")).unwrap();
    assert!(f.full().contains("names"));
    f.run();
    f.assert_mirror();
    // Not saved: the state would have to be converted.
    assert!(!f.file().exists());
    f.run();
    assert!(is_fast(&f.plan()));
}
