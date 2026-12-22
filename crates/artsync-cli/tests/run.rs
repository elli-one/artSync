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
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("share"))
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

/// The names in the log directory, sorted.
fn logs(s: &Setup) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(s.path("share/artsync/logs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn set_keep(s: &Setup, logs: &str) {
    fs::create_dir_all(s.path("config/artsync")).unwrap();
    let text = format!(r#"{{"format_version":1,"logs":{logs}}}"#);
    fs::write(s.path("config/artsync/settings.json"), text).unwrap();
}

#[test]
fn logs_of_successful_runs() {
    let s = Setup::new(|_| {});
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert!(all_output(&o).contains("log  not kept"), "{o:?}");
    assert_eq!(logs(&s), [""; 0]);
    // Nothing is created in the home directory.
    assert!(!s.path("home/artsync").exists());

    set_keep(&s, r#"{"keep_successful":true}"#);
    fs::write(s.path("t/old2"), "bye").unwrap();
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    let names = logs(&s);
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[0].ends_with("_NAS_my-job.html"), "{names:?}");
    let path = s.path("share/artsync/logs").join(&names[0]);
    assert!(all_output(&o).contains(&format!("log  {}\n", path.display())));
    let html = fs::read_to_string(&path).unwrap();
    assert!(html.contains("<summary>Deleted (1)") && html.contains("old2"));

    // The job overrides the settings; a relative or unwritable directory is reported.
    set_keep(&s, r#"{"dir":"logs"}"#);
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    fs::write(s.path("t/old3"), "bye").unwrap();
    set_keep(&s, r#"{"dir":"~/file"}"#);
    fs::create_dir_all(s.path("home")).unwrap();
    fs::write(s.path("home/file"), "").unwrap();
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    assert!(all_output(&o).contains("the log cannot be written"));
    assert!(s.path("t/old3").exists());
}

#[test]
fn a_killed_run_leaves_a_log() {
    let s = Setup::new(|j| j.behaviour.parallel_copies = 1);
    for i in 0..60 {
        fs::write(s.path("s").join(format!("big{i:02}")), vec![1u8; 16 << 20]).unwrap();
    }
    let mut child = s
        .command(&["run", "NAS/my-job", "--yes"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    while !s.path("t/big02").exists() {
        std::thread::sleep(Duration::from_millis(1));
    }
    child.kill().unwrap();
    if child.wait().unwrap().success() {
        eprintln!("skipped: finished before the signal arrived");
        return;
    }
    let names = logs(&s);
    assert_eq!(names.len(), 1, "{names:?}");
    let text = fs::read_to_string(s.path("share/artsync/logs").join(&names[0])).unwrap();
    assert!(text.contains(r#""path":"big01""#), "{text}");

    // The next run completes it, although it is successful itself.
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let names = logs(&s);
    assert_eq!(names.len(), 2, "{names:?}");
    let html = fs::read_to_string(s.path("share/artsync/logs").join(&names[0])).unwrap();
    assert!(html.contains("interrupted") && html.contains("big01"));
}

#[test]
fn metadata_and_directory_times_are_reported() {
    let s = Setup::new(|_| {});
    set_keep(&s, r#"{"keep_successful":true}"#);
    fs::create_dir(s.path("s/dir")).unwrap();
    s.artsync(&["run", "NAS/my-job", "--yes"]);
    // Only the time of a directory differs.
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::open(s.path("t/dir"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    let o = s.artsync(&["run", "NAS/my-job", "--yes", "--threads", "3"]);
    let text = all_output(&o);
    assert!(
        text.contains("0 metadata updated, 1 directory times set"),
        "{text}"
    );
    assert!(text.contains("  scan    source: 3 threads ("), "{text}");
    assert!(text.contains(", specified)"), "{text}");
    let history = fs::read_to_string(s.path("state/artsync/history.jsonl")).unwrap();
    assert!(
        history
            .lines()
            .last()
            .unwrap()
            .contains(r#""dir_times_set":1"#)
    );
    let html = text
        .lines()
        .find_map(|l| l.strip_prefix("  log  "))
        .unwrap();
    let html = fs::read_to_string(html).unwrap();
    assert!(
        html.contains("<th>Directory times set<td class=n>1<td class=n>1"),
        "{html}"
    );
    assert!(
        html.contains("<th>Scan<td class=p>source: 3 threads"),
        "{html}"
    );
}

// ------------------------------------------------------------ commands of the job

/// `{dir}` in the commands is the directory of the test.
fn with_hooks(pre: &[&str], post: &[&str]) -> Setup {
    let s = Setup::new(|_| {});
    let file = s.path("jobs/NAS/my-job.json");
    let mut job = artsync_config::load_job(&file).unwrap();
    let dir = s.dir.path().to_str().unwrap();
    let commands = |c: &[&str]| c.iter().map(|c| c.replace("{dir}", dir)).collect();
    job.hooks.pre = commands(pre);
    job.hooks.post = commands(post);
    save_job(&file, &job).unwrap();
    s
}

const NOTE_STATUS: &str = "echo $ARTSYNC_STATUS >> {dir}/status";

fn status_of(s: &Setup) -> String {
    fs::read_to_string(s.path("status")).unwrap_or_default()
}

#[test]
fn commands_need_an_explicit_permission() {
    let s = with_hooks(&["touch {dir}/ran"], &[NOTE_STATUS]);
    let o = s.artsync(&["plan", "NAS/my-job"]);
    assert!(all_output(&o).contains("which `plan` does not execute: before the scan: touch"));
    for args in [&["run", "NAS/my-job", "--yes"][..], &["run", "NAS/my-job"]] {
        let o = s.artsync(args);
        assert_eq!(o.status.code(), Some(3), "{o:?}");
        assert!(all_output(&o).contains("before the scan  touch"), "{o:?}");
        assert!(s.path("t/old").exists());
    }
    let o = s.artsync(&["run", "NAS/my-job", "--yes", "--no-hooks"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(!s.path("t/old").exists());
    assert!(!s.path("ran").exists() && status_of(&s).is_empty());
}

#[test]
fn commands_before_and_after_the_run() {
    let s = with_hooks(
        &["echo dump > {dir}/s/dump; echo 'dump <done>'"],
        &[NOTE_STATUS, "exit 4", "touch {dir}/last"],
    );
    let o = s.artsync(&["run", "NAS/my-job", "--yes", "--allow-hooks"]);
    // Created before the scan, so it is part of the run.
    assert!(s.path("t/dump").exists(), "{o:?}");
    assert_eq!(status_of(&s), "success\n");
    // A failed command at the end is a warning and does not stop the others.
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(s.path("last").exists());
    let names = logs(&s);
    let html = fs::read_to_string(s.path("share/artsync/logs").join(&names[0])).unwrap();
    for part in [
        "Commands (4)",
        "dump &lt;done&gt;",
        "exit code 4",
        "Copied (2)",
        "The command",
    ] {
        assert!(
            html.to_lowercase().contains(&part.to_lowercase()),
            "{part}: {html}"
        );
    }
}

#[test]
fn a_run_that_does_not_start_cleans_up() {
    // The command fails, or it empties the source (e.g. because it unmounts something).
    for pre in ["echo no; false", "rm -r {dir}/s/*"] {
        let s = with_hooks(&[pre, "touch {dir}/second"], &[NOTE_STATUS]);
        let o = s.artsync(&["run", "NAS/my-job", "--yes", "--allow-hooks"]);
        assert_eq!(o.status.code(), Some(3), "{o:?}");
        assert!(s.path("t/old").exists());
        assert_eq!(s.path("second").exists(), pre.starts_with("rm"));
        assert_eq!(status_of(&s), "not_started\n");
        let names = logs(&s);
        let html = fs::read_to_string(s.path("share/artsync/logs").join(&names[0])).unwrap();
        assert!(
            html.contains("<span class=\"status not_started\">"),
            "{html}"
        );
    }
}

#[test]
fn cancelling_a_command() {
    let s = with_hooks(&["touch {dir}/started; sleep 30"], &[NOTE_STATUS]);
    let mut child = s
        .command(&["run", "NAS/my-job", "--yes", "--allow-hooks"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    while !s.path("started").exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let pid = child.id().to_string();
    Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(3));
    assert_eq!(status_of(&s), "not_started\n");
    assert!(s.path("t/old").exists());
}

// ------------------------------------------------------------ fast mode

#[test]
fn fast_mode() {
    let s = Setup::new(|j| j.behaviour.fast_mode = true);
    let run = |args: &[&str]| {
        let o = s.artsync(&[&["run", "NAS/my-job", "--yes"], args].concat());
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        all_output(&o)
    };
    assert!(run(&[]).contains("no saved state"));
    fs::write(s.path("s/more"), "1").unwrap();
    assert!(run(&[]).contains("target not scanned"));
    assert!(s.path("t/more").exists());
    assert!(run(&["--full-scan"]).contains("requested"));
    // A dry run neither uses up nor removes the state.
    for _ in 0..2 {
        let o = s.artsync(&["plan", "NAS/my-job"]);
        assert!(all_output(&o).contains("8 runs until"), "{o:?}");
    }

    // A run without fast mode, or of another job with this target, makes it worthless.
    let file = s.path("jobs/NAS/my-job.json");
    let mut job = artsync_config::load_job(&file).unwrap();
    job.behaviour.fast_mode = false;
    job.target = s.path("t/sub");
    job.source = s.path("s/sub");
    save_job(&s.path("jobs/other.json"), &job).unwrap();
    let o = s.artsync(&["run", "other", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(run(&[]).contains("no saved state"));
}

// ------------------------------------------------------------ groups and the log

/// Adds a job `id` that copies a file `x` to a target of its own.
fn add_job(s: &Setup, id: &str, change: impl FnOnce(&mut Job)) -> PathBuf {
    let name = id.replace('/', "_");
    let (src, dst) = (s.path("src").join(&name), s.path("dst").join(&name));
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(src.join("x"), "1").unwrap();
    let mut job = Job::new(format!("Name of {id}"), src, &dst);
    change(&mut job);
    save_job(&s.path(&format!("jobs/{id}.json")), &job).unwrap();
    dst.join("x")
}

#[test]
fn running_a_group() {
    let s = Setup::new(|_| {});
    let good = add_job(&s, "G/a", |_| {});
    let refused = add_job(&s, "G/b", |j| j.source = "/nonexistent".into());
    let after = add_job(&s, "G/sub/c", |_| {});
    let disabled = add_job(&s, "G/d", |j| j.enabled = false);
    let other = add_job(&s, "G2/e", |_| {});
    let o = s.artsync(&["plan", "G"]);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(all_output(&o).contains("[3/3] G/sub/c"), "{o:?}");
    // Without `--yes`, nothing happens.
    assert_eq!(s.artsync(&["run", "G"]).status.code(), Some(3));
    assert!(!good.exists());

    let o = s.artsync(&["run", "G", "G/a", "--yes"]);
    let text = all_output(&o);
    assert_eq!(o.status.code(), Some(2), "{text}");
    // An error does not stop the following jobs.
    assert!(good.exists() && after.exists() && !refused.exists());
    assert!(!disabled.exists() && !other.exists());
    assert!(text.contains("skipped: G/d is disabled"), "{text}");
    assert!(
        text.contains("\nG/a      success\nG/b      error: "),
        "{text}"
    );
    assert!(text.contains("\nG/sub/c  success\n"), "{text}");

    // Options that switch off a safety rule are meant for one job.
    for option in [
        &["--allow-deletions", "5"][..],
        &["--create-target"],
        &["--delete-first"],
        &["--allow-changed-device"],
        &["--allow-unmounted-source"],
    ] {
        let o = s.artsync(&[&["run", "G2", "--yes"], option].concat());
        assert_eq!(o.status.code(), Some(3), "{o:?}");
        assert!(all_output(&o).contains("single job"), "{o:?}");
    }
    assert!(!other.exists());

    fs::write(s.path("jobs/G2/broken.json"), "{").unwrap();
    let o = s.artsync(&["run", "G2", "--yes"]);
    assert!(other.exists());
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(all_output(&o).contains("broken.json"), "{o:?}");

    let o = s.artsync(&["run", "--all-jobs", "--yes"]);
    assert!(all_output(&o).contains("[5/5]"), "{o:?}");
    assert!(!s.path("t/old").exists() && !disabled.exists());
    assert_eq!(s.artsync(&["run", "--yes"]).status.code(), Some(2));
    assert_eq!(
        s.artsync(&["run", "nothing", "--yes"]).status.code(),
        Some(2)
    );
}

#[test]
fn a_job_has_priority_over_a_group_with_the_same_name() {
    let s = Setup::new(|_| {});
    let job = add_job(&s, "X", |_| {});
    let member = add_job(&s, "X/y", |j| j.name = "Z".into());
    let in_z = add_job(&s, "Z/z", |_| {});
    assert_eq!(s.artsync(&["run", "X", "--yes"]).status.code(), Some(0));
    assert!(job.exists() && !member.exists());
    assert_eq!(s.artsync(&["run", "X/", "--yes"]).status.code(), Some(0));
    assert!(member.exists());
    let o = s.artsync(&["run", "Z", "--yes"]);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(!in_z.exists());
}

#[test]
fn cancelling_a_group_starts_no_other_job() {
    let s = Setup::new(|_| {});
    let started = s.path("started");
    add_job(&s, "G/a", |j| {
        j.hooks.pre = vec![format!("touch {}; sleep 30", started.display())];
        // Resets the cancellation, but only for itself.
        j.hooks.post = vec!["true".into()];
    });
    let second = add_job(&s, "G/b", |_| {});
    let mut child = s
        .command(&["run", "G", "--yes", "--allow-hooks"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    while !started.exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let pid = child.id().to_string();
    Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(3));
    assert!(!second.exists());
}

#[test]
fn commands_with_a_condition() {
    let s = with_hooks(&[], &[NOTE_STATUS]);
    let file = s.path("jobs/NAS/my-job.json");
    let mut job = artsync_config::load_job(&file).unwrap();
    let echo = |what: &str| vec![format!("echo {what} >> {}", s.path("status").display())];
    job.hooks.post_success = echo("good");
    job.hooks.post_error = echo("bad");
    save_job(&file, &job).unwrap();
    let args = ["run", "NAS/my-job", "--yes", "--allow-hooks"];
    let o = s.artsync(&args);
    assert!(all_output(&o).contains("after an error"), "{o:?}");
    assert_eq!(status_of(&s), "good\nsuccess\n");
    fs::remove_dir_all(s.path("s")).unwrap();
    s.artsync(&args);
    assert_eq!(status_of(&s), "good\nsuccess\nbad\nnot_started\n");
}

#[test]
fn the_log_command() {
    let s = Setup::new(|_| {});
    let log = |args: &[&str]| {
        let mut c = s.command(&[]);
        // Without `--dir`, which `log` does not need.
        c = {
            let mut n = Command::new(c.get_program());
            n.arg("log").args(args);
            for (k, v) in c.get_envs() {
                n.env(k, v.unwrap());
            }
            n
        };
        let o = c.output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    };
    assert_eq!(log(&[]), "no runs found\n");
    s.artsync(&["run", "NAS/my-job", "--yes"]);
    add_job(&s, "G/a", |j| {
        j.hooks.pre = vec!["echo oops; exit 7".into()];
    });
    s.artsync(&["run", "G/a", "--yes", "--allow-hooks"]);
    // As after a power failure.
    let dir = s.path("share/artsync/logs");
    let start = r#"{"event":"start","job_file":"/j.json","job_id":"G/crash","job_name":"C","started":"2026-01-02T03:04:05Z"}"#;
    let crashed = dir.join("2026-01-02_030405_G_crash.jsonl");
    fs::write(
        &crashed,
        format!("{start}\n{{\"event\":\"warning\",\"path\":\"p\",\"message\":\"hm\"}}\n{{\"ev"),
    )
    .unwrap();

    let all = log(&[]);
    let lines: Vec<_> = all.lines().collect();
    assert_eq!(lines.len(), 4, "{all}");
    assert!(lines[0].starts_with("STARTED"));
    assert!(lines[1].contains("G/crash     interrupted"), "{all}");
    assert!(
        lines[2].contains("NAS/my-job  success      1       1"),
        "{all}"
    );
    assert!(lines[3].contains("G/a         not started"), "{all}");
    assert_eq!(log(&["G"]).lines().count(), 3);
    assert_eq!(log(&["NAS/my-job"]).lines().count(), 2);
    assert_eq!(log(&["My job"]).lines().count(), 2);
    assert_eq!(log(&["--problems"]).lines().count(), 3);
    assert_eq!(log(&["-n", "1"]).lines().count(), 2);
    let last = log(&["--last"]);
    assert!(
        last.contains("command: echo oops; exit 7: exit code 7"),
        "{last}"
    );
    assert!(log(&["G/crash", "--last"]).contains("warning: p: hm"));
    assert!(log(&["NAS", "--last"]).contains("not kept"));
}

/// Earlier versions stored the logs in the state directory.
#[test]
fn logs_of_earlier_versions_are_found() {
    let s = Setup::new(|_| {});
    set_keep(&s, r#"{"keep_successful":true}"#);
    s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(logs(&s).len(), 2);
    let (new, old) = (s.path("share/artsync/logs"), s.path("state/artsync/logs"));
    fs::rename(&new, &old).unwrap();
    fs::remove_file(s.path("state/artsync/history.jsonl")).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_artsync"));
    let c = c.arg("log").env("XDG_CONFIG_HOME", s.path("config"));
    let c = c.env("XDG_STATE_HOME", s.path("state"));
    let o = c.env("XDG_DATA_HOME", s.path("share")).output().unwrap();
    assert!(all_output(&o).contains("NAS/my-job"), "{o:?}");
    // They are kept, and new ones are stored in the new place.
    s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(logs(&s).len(), 2);
    assert_eq!(fs::read_dir(old).unwrap().count(), 2);
}

#[test]
fn verified_copies_and_comparison_of_contents() {
    let s = Setup::new(|j| j.behaviour.verify = true);
    let o = s.artsync(&["run", "NAS/my-job", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(all_output(&o).contains("copies verified"), "{o:?}");
    // The target is damaged without any other trace.
    let file = s.path("t/sub/new");
    let time = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, "hellO").unwrap();
    let f = fs::File::options().write(true).open(&file).unwrap();
    f.set_modified(time).unwrap();
    drop(f);
    let o = s.artsync(&["plan", "NAS/my-job"]);
    assert!(!all_output(&o).contains("sub/new"), "{o:?}");
    let o = s.artsync(&["plan", "NAS/my-job", "--contents"]);
    let text = all_output(&o);
    assert!(
        text.contains("sub/new") && text.contains("one side may be damaged"),
        "{text}"
    );
    let o = s.artsync(&["run", "NAS/my-job", "--contents", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "hello");
}
