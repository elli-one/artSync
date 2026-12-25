//! Leaving out entries of a plan. Whatever is chosen, the run must succeed, everything that
//! was left out must stay as it was, and everything else must be done.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use artsync_config::Job;
use artsync_core::plan::SafetyWarning;
use artsync_core::scan::ScanControl;
use artsync_core::{
    Action, Allow, DiffKind, Plan, PlanOptions, RunControl, RunStatus, execute, plan_job,
};

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        // xorshift
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Few names, so that the same path often has different types in source and target.
fn fill(dir: &Path, depth: u32, r: &mut Random, files: &mut Vec<PathBuf>) {
    fs::create_dir_all(dir).unwrap();
    for name in ["a", "b", "c", "d"] {
        let p = dir.join(name);
        match r.below(6) {
            0 | 1 if depth < 3 => fill(&p, depth + 1, r, files),
            2 => std::os::unix::fs::symlink(["x", "y"][r.below(2) as usize], &p).unwrap(),
            3 if !files.is_empty() => {
                let first = &files[r.below(files.len() as u64) as usize];
                fs::hard_link(first, &p).unwrap();
            }
            3 | 4 => {
                fs::write(&p, "x".repeat(r.below(3) as usize)).unwrap();
                files.push(p);
            }
            _ => {}
        }
    }
}

fn plan(job: &Job, opts: &PlanOptions) -> Plan {
    plan_job("test", job, opts, &ScanControl::default()).unwrap()
}

/// What is to be done, without the consequences for the time of directories. Whether a file
/// is copied or linked depends on which of its names already exist.
fn work(plan: &Plan) -> BTreeSet<(PathBuf, bool)> {
    let done = plan.items.iter().filter(|i| Plan::can_leave_out(i));
    done.map(|i| {
        let deletes = matches!(i.action, Action::DeleteFile | Action::DeleteDir);
        (i.rel_path.clone(), deletes)
    })
    .collect()
}

#[test]
fn any_choice_leads_to_a_consistent_result() {
    let mut left_out = 0;
    for seed in 1..=150 {
        let mut r = Random(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed));
        let dir = tempfile::tempdir().unwrap();
        let (s, t) = (dir.path().join("s"), dir.path().join("t"));
        fill(&s, 0, &mut r, &mut Vec::new());
        fill(&t, 0, &mut r, &mut Vec::new());
        fs::write(s.join("always"), "1").unwrap();
        let mut job = Job::new("test", s, t);
        job.safety.max_delete_percent = 100;
        job.behaviour.hardlinks = seed % 2 == 0;
        job.behaviour.fast_mode = seed % 3 == 0;
        let opts = PlanOptions {
            saved_target: Some(dir.path().join("saved")),
            delete_first: seed % 5 == 0,
            ..PlanOptions::default()
        };
        let mut p = plan(&job, &opts);
        let all = work(&p);
        let one_in = 2 + r.below(8);
        let chosen: Vec<bool> = p.items.iter().map(|_| r.below(one_in) == 0).collect();
        let wanted: BTreeSet<_> = p
            .items
            .iter()
            .zip(&chosen)
            .filter(|(i, c)| **c && Plan::can_leave_out(i))
            .map(|(i, _)| i.rel_path.clone())
            .collect();
        let chosen_keys: BTreeSet<_> = p
            .items
            .iter()
            .zip(&chosen)
            .filter(|(_, c)| **c)
            .map(|(i, _)| {
                let key = (i.rel_path.clone(), i.makes_way_for.clone());
                (key, format!("{:?}", i.action))
            })
            .collect();
        p.leave_out(&chosen);
        if seed % 7 == 0 {
            // As if this had been decided before comparing.
            let mut first = p.clone();
            first.put_deletions_first();
            let mut other = plan(
                &job,
                &PlanOptions {
                    delete_first: true,
                    ..opts.clone()
                },
            );
            // The same choice, although the order differs.
            let key = |i: &artsync_core::PlanItem| (i.rel_path.clone(), i.makes_way_for.clone());
            let again: Vec<bool> = other
                .items
                .iter()
                .map(|i| chosen_keys.contains(&(key(i), format!("{:?}", i.action))))
                .collect();
            other.leave_out(&again);
            // Something else may write to the disk of the test.
            other.set_available(first.space.available);
            assert_eq!(
                (first.space, &first.summary),
                (other.space, &other.summary),
                "seed {seed}"
            );
            p = first;
        }
        let rest = work(&p);
        assert!(rest.is_subset(&all), "seed {seed}");
        left_out += all.len() - rest.len();
        let report = execute(&p, &job, &Allow::default(), &RunControl::default(), &|_| {}).unwrap();
        assert_eq!(report.status(), RunStatus::Success, "{seed}: {report:?}");
        if job.behaviour.fast_mode {
            let file = opts.saved_target.as_deref().unwrap();
            // Not possible e.g. if there is no reliable device.
            if artsync_core::saved::save(file, &p, &job, &report).is_ok() {
                let full = PlanOptions {
                    full_scan: true,
                    ..opts.clone()
                };
                assert_eq!(plan(&job, &full).deviations, [] as [PathBuf; 0], "{seed}");
            }
        }
        let next = plan(&job, &PlanOptions::default());
        let open: BTreeSet<_> = work(&next);
        let expected: BTreeSet<_> = all.difference(&rest).cloned().collect();
        if job.behaviour.hardlinks {
            // Which name is copied and which ones are links may change.
            assert!(wanted.iter().all(|w| open.iter().any(|(p, _)| p == w)
                || next.items.iter().any(|i| i.link_to.as_ref() == Some(w))
                || all.iter().any(|(p, _)| p == w)));
            let deleted = |s: &BTreeSet<(PathBuf, bool)>| -> BTreeSet<_> {
                s.iter().filter(|(_, d)| *d).cloned().collect()
            };
            assert_eq!(deleted(&open), deleted(&expected), "seed {seed}");
        } else {
            assert_eq!(open, expected, "seed {seed}");
        }
    }
    assert!(left_out > 500, "{left_out}");
}

#[test]
fn what_depends_on_an_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (s, t) = (dir.path().join("s"), dir.path().join("t"));
    let write = |p: PathBuf| {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "1").unwrap();
    };
    for f in ["new/a", "new/sub/b", "other", "way"] {
        write(s.join(f));
    }
    for f in ["old/a", "old/sub/b", "old/sub/c", "way/x/y"] {
        write(t.join(f));
    }
    let mut job = Job::new("test", s, t);
    job.safety.max_delete_percent = 30;
    let p = plan(&job, &PlanOptions::default());
    let left_out = |names: &[&str]| -> Vec<String> {
        let choose = |i: &artsync_core::PlanItem| names.iter().any(|n| i.rel_path == Path::new(n));
        let chosen: Vec<bool> = p.items.iter().map(choose).collect();
        let mask = p.dependents(&chosen);
        let mut out: Vec<_> = p
            .items
            .iter()
            .zip(mask)
            .filter(|(i, out)| *out && i.action != Action::SetDirTimes)
            .map(|(i, _)| i.rel_path.to_str().unwrap().to_owned())
            .collect();
        out.sort();
        out
    };
    assert_eq!(left_out(&["other"]), ["other"]);
    assert_eq!(left_out(&["new/a"]), ["new/a"]);
    assert_eq!(left_out(&["new"]), ["new", "new/a", "new/sub", "new/sub/b"]);
    // Keeping a file keeps the directories it is in, but nothing else.
    assert_eq!(left_out(&["old/sub/b"]), ["old", "old/sub", "old/sub/b"]);
    assert_eq!(
        left_out(&["old/sub"]),
        ["old", "old/sub", "old/sub/b", "old/sub/c"]
    );
    // What makes way for an entry goes with it.
    let way = ["way", "way", "way/x", "way/x/y"];
    assert_eq!(left_out(&["way"]), way);
    assert_eq!(left_out(&["way/x/y"]), way);

    // The numbers that the safety rules are based on follow.
    let many = |p: &Plan| {
        p.warnings.iter().find_map(|w| match w {
            SafetyWarning::ManyDeletions { deletions, .. } => Some(*deletions),
            _ => None,
        })
    };
    assert_eq!(many(&p), Some(8));
    let mut fewer = p.clone();
    fewer.leave_out(
        &p.items
            .iter()
            .map(|i| i.rel_path == Path::new("old/a"))
            .collect::<Vec<_>>(),
    );
    assert_eq!((fewer.summary.deletions(), many(&fewer)), (6, Some(6)));
    assert_eq!(fewer.summary.skip.count, 2);
    let mut none = p.clone();
    none.leave_out(
        &p.items
            .iter()
            .map(|i| i.diff == DiffKind::OnlyTarget || i.rel_path == Path::new("way"))
            .collect::<Vec<_>>(),
    );
    assert_eq!((none.summary.deletions(), many(&none)), (0, None));
    assert_eq!(none.summary.copy_new.count, 3);
}
