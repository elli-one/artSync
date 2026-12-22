//! `artsync list jobs` and `artsync jobs`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use artsync_config::{Job, save_job};

fn artsync(args: &[&str], dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_artsync"))
        .args(args)
        // Not the history of the user who runs the tests.
        .env("XDG_STATE_HOME", "/nonexistent")
        .env("XDG_DATA_HOME", "/nonexistent")
        .arg("--dir")
        .arg(dir)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn setup(dir: &Path) {
    let save = |file: &str, job: &Job| save_job(&dir.join(file), job).unwrap();
    save("z.json", &Job::new("alpha", "/a", "/mnt/a"));
    // Precomposed and decomposed umlauts have the same width on the screen.
    let long = "/home/user/Bücher/ein/sehr/langer/Pfad";
    save("NAS/b.json", &Job::new("Bücher", long, "/mnt/b"));
    save("NAS/c.json", &Job::new("Bu\u{308}ro", "/c", "/mnt/c"));
    let mut off = Job::new("Zeta", "/z", "/mnt/zzzzz");
    off.enabled = false;
    save("a.json", &off);
}

#[test]
fn table_is_sorted_and_aligned() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path());
    let o = artsync(&["list", "jobs"], d.path());
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let s = " ";
    let expected = [
        format!("NAME    SOURCE{s:32}  TARGET      LAST RUN"),
        format!("alpha   /a{s:36}  /mnt/a      never"),
        format!("Bu\u{308}ro    /c{s:36}  /mnt/c      never"),
        "Bücher  /home/user/Bücher/ein/sehr/langer/Pfad  /mnt/b      never".to_owned(),
        format!("Zeta    /z{s:36}  /mnt/zzzzz  never  [disabled]"),
    ];
    let text = stdout(&o);
    assert_eq!(text.lines().collect::<Vec<_>>(), expected, "{text}");
}

#[test]
fn a_dry_run_is_not_a_run() {
    let d = tempfile::tempdir().unwrap();
    for p in ["s", "t"] {
        fs::create_dir(d.path().join(p)).unwrap();
    }
    fs::write(d.path().join("s/x"), "x").unwrap();
    let jobs = d.path().join("jobs");
    let job = Job::new("job", d.path().join("s"), d.path().join("t"));
    save_job(&jobs.join("job.json"), &job).unwrap();
    let plan = artsync(&["plan", "job"], &jobs);
    assert_eq!(plan.status.code(), Some(0), "{plan:?}");
    let text = stdout(&artsync(&["list", "jobs"], &jobs));
    assert!(text.trim_end().ends_with("never"), "{text}");
}

#[test]
fn broken_and_missing_jobs() {
    let d = tempfile::tempdir().unwrap();
    for cmd in [&["list", "jobs"][..], &["jobs"]] {
        let o = artsync(cmd, &d.path().join("missing"));
        assert_eq!(o.status.code(), Some(0));
        assert!(stdout(&o).starts_with("no jobs in "));
    }
    setup(d.path());
    fs::write(d.path().join("broken.json"), "{").unwrap();
    for cmd in [&["list", "jobs"][..], &["jobs"]] {
        let o = artsync(cmd, d.path());
        assert_eq!(o.status.code(), Some(1));
        assert!(stdout(&o).contains("alpha") || stdout(&o).contains("NAS/b"));
        assert!(String::from_utf8_lossy(&o.stderr).contains("broken.json"));
    }
}

#[test]
fn jobs_still_lists_ids() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path());
    let text = stdout(&artsync(&["jobs"], d.path()));
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[0], format!("{:<40} /z → /mnt/zzzzz  [disabled]", "a"));
    assert_eq!(lines[1], format!("{:<40} /a → /mnt/a", "z"));
    assert!(lines[2].starts_with("NAS/b "));
}
