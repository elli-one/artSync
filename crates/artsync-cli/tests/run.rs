//! `artsync run` as a user calls it.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use artsync_config::{Job, save_job};
use tempfile::TempDir;

struct Setup {
    dir: TempDir,
}

impl Setup {
    fn new(change: impl FnOnce(&mut Job)) -> Self {
        let s = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        for d in ["s/sub", "t"] {
            fs::create_dir_all(s.path(d)).unwrap();
        }
        for i in 0..10 {
            let name = format!("same{i}");
            fs::write(s.path("s").join(&name), "x").unwrap();
            fs::copy(s.path("s").join(&name), s.path("t").join(&name)).unwrap();
        }
        fs::write(s.path("s/sub/new"), "hello").unwrap();
        fs::write(s.path("t/old"), "bye").unwrap();
        let mut job = Job::new("My job", s.path("s"), s.path("t"));
        change(&mut job);
        save_job(&s.path("jobs/NAS/my-job.json"), &job).unwrap();
        s
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_artsync"));
        c.args(args)
            .arg("--dir")
            .arg(self.path("jobs"))
            .env("XDG_STATE_HOME", self.path("state"))
            .stdin(Stdio::null());
        c
    }

    fn artsync(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// `artsync list jobs`, last column.
    fn last_run(&self) -> String {
        let o = self.artsync(&["list", "jobs"]);
        let text = String::from_utf8(o.stdout).unwrap();
        let line = text.lines().nth(1).unwrap();
        line.split(self.path("t").to_str().unwrap())
            .nth(1)
            .unwrap()
            .trim()
            .to_owned()
    }
}

fn all_output(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
}

#[test]
fn run_and_history() {
    let s = Setup::new(|_| {});
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    let text = all_output(&o);
    assert_eq!(o.status.code(), Some(0), "{text}");
    // What matters is visible before the run.
    assert!(text.contains(&format!("source  {}\n", s.path("s").display())));
    assert!(text.contains(&format!("target  {}\n", s.path("t").display())));
    assert!(text.contains("delete     old  (3 B)\n"), "{text}");
    assert!(text.contains("delete files                   1"), "{text}");
    assert!(text.contains("SUCCESS\n  1 copied"), "{text}");
    assert!(!s.path("t/old").exists());
    assert_eq!(fs::read(s.path("t/sub/new")).unwrap(), b"hello");

    let last = s.last_run();
    assert!(last.ends_with("  success"), "{last}");
    assert!(last.starts_with("20"), "{last}");
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert!(all_output(&o).contains("Nothing to do."));
    let history = fs::read_to_string(s.path("state/artsync/history.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 2);
}

#[test]
fn nothing_happens_without_confirmation() {
    let s = Setup::new(|_| {});
    let o = s.artsync(&["run", "NAS/my-job"]);
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    assert!(all_output(&o).contains("nothing was changed"));
    assert!(s.path("t/old").exists() && !s.path("t/sub").exists());
    assert_eq!(s.last_run(), "never");
}

#[test]
fn yes_does_not_confirm_too_many_deletions() {
    let s = Setup::new(|j| j.safety.max_delete_percent = 5);
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    assert!(all_output(&o).contains("--allow-deletions"));
    assert!(s.path("t/old").exists() && !s.path("t/sub").exists());
    let o = s.artsync(&["run", "NAS/my-job", "--yes", "--allow-deletions", "1"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(!s.path("t/old").exists());
}

#[test]
fn disabled_jobs_and_missing_directories() {
    let s = Setup::new(|j| j.enabled = false);
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    assert!(s.path("t/old").exists());

    let s = Setup::new(|_| {});
    fs::rename(s.path("t"), s.path("t2")).unwrap();
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    assert!(!s.path("t").exists());
    fs::rename(s.path("t2"), s.path("t")).unwrap();
    fs::remove_dir_all(s.path("s")).unwrap();
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(s.path("t/old").exists());
}

#[test]
fn ctrl_c_stops_the_run() {
    let s = Setup::new(|j| j.behaviour.parallel_copies = 1);
    // Enough files to be still busy when the signal arrives.
    for i in 0..60 {
        fs::write(s.path("s").join(format!("big{i:02}")), vec![1u8; 16 << 20]).unwrap();
    }
    let child = s
        .command(&["run", "NAS/my-job", "--yes"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Before the first copy, the signal would end the program without a trace.
    while !s.path("t/big01").exists() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let kill = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
    assert!(kill.unwrap().success());
    let o = child.wait_with_output().unwrap();
    if o.status.code() == Some(0) {
        eprintln!("skipped: finished before the signal arrived");
        return;
    }
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    assert!(all_output(&o).contains("ABORTED: cancelled by the user"));
    assert!(s.last_run().ends_with("aborted"));
    // Surplus files are deleted at the end only.
    assert!(s.path("t/old").exists());
    let hidden = fs::read_dir(s.path("t"))
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with('.')
        })
        .count();
    assert_eq!(hidden, 0);
}
