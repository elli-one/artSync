//! Tests of the log of a run with temporary directories.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use artsync_config::{DeleteMode, Job};
use artsync_core::log::{self, RunLog};
use artsync_core::scan::ScanControl;
use artsync_core::{Allow, PlanOptions, Report, RunControl, RunStatus, execute, plan_job};
use serde_json::Value;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    job: Job,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (s, t) = (dir.path().join("source"), dir.path().join("target"));
        fs::create_dir(&s).unwrap();
        fs::create_dir(&t).unwrap();
        fs::write(s.join("a"), "new").unwrap();
        let mut job = Job::new("<b>Job</b>", s, t);
        job.safety.max_delete_percent = 100;
        let file = dir.path().join("job.json");
        Self { dir, job, file }
    }

    fn logs(&self) -> PathBuf {
        self.dir.path().join("logs")
    }

    fn run(&self, control: &RunControl) -> (Report, Option<PathBuf>) {
        let plan = plan_job(
            "group/job",
            &self.job,
            &PlanOptions::default(),
            &ScanControl::default(),
        )
        .unwrap();
        let log = RunLog::create(&self.logs(), &self.file, "group/job", &self.job).unwrap();
        log.plan(&plan).unwrap();
        let mut r = execute(&plan, &self.job, &Allow::default(), control, &|e| {
            log.event(&e).unwrap();
        })
        .unwrap();
        let path = log.finish(&mut r, true);
        (r, path)
    }
}

fn lines(html: &Path) -> Vec<Value> {
    fs::read_to_string(html.with_extension("jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn count(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[test]
fn every_action_is_listed() {
    let f = Fixture::new();
    let (s, t) = (&f.job.source, &f.job.target);
    fs::write(t.join("a"), "older").unwrap();
    fs::write(s.join("locked"), "x").unwrap();
    fs::write(t.join("gone"), "xy").unwrap();
    fs::write(t.join(".artsync-tmp-0123456789abcdef"), "half").unwrap();
    let (r, path) = f.run(&RunControl::default());
    assert_eq!(r.status(), RunStatus::Success, "{r:?}");
    let path = path.unwrap();
    let all = lines(&path);
    let actions: Vec<_> = all
        .iter()
        .filter(|v| v["event"] == "done")
        .map(|v| (v["action"].as_str().unwrap(), v["path"].as_str().unwrap()))
        .collect();
    assert!(actions.contains(&("overwrite", "a")), "{actions:?}");
    assert!(actions.contains(&("copy_new", "locked")));
    assert!(actions.contains(&("delete_file", "gone")));
    assert_eq!(all[0]["event"], "start");
    assert_eq!(all.last().unwrap()["status"], "success");
    assert!(all.iter().any(|v| v["event"] == "temp_removed"));

    let html = fs::read_to_string(&path).unwrap();
    assert!(html.contains("&lt;b&gt;Job&lt;/b&gt;") && !html.contains("<b>Job"));
    for part in [
        "Deleted (1)",
        "Overwritten (1)",
        "Copied (1)",
        "Cleaned up (1)",
        "Source",
        "Start",
        "End",
        "class=p>gone<td",
    ] {
        assert!(html.contains(part), "{part}: {html}");
    }
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn strange_names_stay_distinguishable() {
    let f = Fixture::new();
    let names: [&[u8]; 6] = [
        b"x\ny",
        br"x\ny",
        b"caf\xe9",
        b"caf\xe8",
        b"\"q\"",
        b"</table><script>",
    ];
    for n in &names {
        // Not every filesystem accepts all of them.
        if fs::write(f.job.target.join(OsStr::from_bytes(n)), "x").is_err() {
            eprintln!("skipped: the name {n:?} is not possible here");
            return;
        }
    }
    let (_, path) = f.run(&RunControl::default());
    let path = path.unwrap();
    // `lines` fails if a name breaks a line.
    let deleted: Vec<_> = lines(&path)
        .into_iter()
        .filter(|v| v["event"] == "done" && v["action"] == "delete_file")
        .collect();
    // The exact bytes can be recovered, also if the last component is a non-UTF-8 name.
    let mut found: Vec<Vec<u8>> = deleted
        .iter()
        .map(|v| match v["path_hex"].as_str() {
            Some(h) => (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
                .collect(),
            None => v["path"].as_str().unwrap().as_bytes().to_vec(),
        })
        .collect();
    found.sort();
    let mut expected = names.map(<[u8]>::to_vec);
    expected.sort();
    assert_eq!(found, expected);

    let html = fs::read_to_string(&path).unwrap();
    for shown in [
        r"&quot;x\ny&quot;<td",
        r"class=p>x\ny<td",
        r"&quot;caf\xe9&quot;",
        r"&quot;caf\xe8&quot;",
        r"&quot;\&quot;q\&quot;&quot;",
        "&lt;/table&gt;&lt;script&gt;",
    ] {
        assert!(html.contains(shown), "{shown}");
    }
    assert!(!html.contains("<script"));
}

#[test]
fn failed_and_cancelled_runs() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let f = Fixture::new();
    let locked = f.job.source.join("locked");
    fs::write(&locked, "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
    fs::write(f.job.target.join("surplus"), "x").unwrap();
    let (r, path) = f.run(&RunControl::default());
    assert_eq!(r.status(), RunStatus::Failed);
    let all = lines(path.as_deref().unwrap());
    let e = all.iter().find(|v| v["event"] == "failed").unwrap();
    assert_eq!(
        (&e["path"], &e["action"]),
        (&"locked".into(), &"copy_new".into())
    );
    assert_eq!(e["errno"], 13);
    assert!(
        all.iter()
            .any(|v| v["event"] == "postponed" && v["path"] == "surplus")
    );
    let html = fs::read_to_string(path.unwrap()).unwrap();
    assert!(html.contains("Errors (1)") && html.contains("Not deleted because of errors (1)"));

    let control = RunControl::default();
    control
        .cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (_, path) = f.run(&control);
    let html = fs::read_to_string(path.unwrap()).unwrap();
    assert!(html.contains("aborted") && html.contains("cancelled by the user"));
}

#[test]
fn versions_are_named() {
    let mut f = Fixture::new();
    f.job.delete.mode = DeleteMode::Versioned;
    fs::write(f.job.target.join("old"), "x").unwrap();
    let expired = ".artsync-versions/2020-01-01_000000-000000001";
    fs::create_dir_all(f.job.target.join(expired)).unwrap();
    let (_, path) = f.run(&RunControl::default());
    let all = lines(&path.unwrap());
    let get = |e: &str| all.iter().find(|v| v["event"] == e).unwrap()["path"].clone();
    assert!(
        Path::new(get("versions_in").as_str().unwrap())
            .join("old")
            .exists()
    );
    assert_eq!(get("versions_expired"), "2020-01-01_000000-000000001");
}

#[test]
fn a_torn_line_is_no_obstacle() {
    let f = Fixture::new();
    let (_, path) = f.run(&RunControl::default());
    let path = path.unwrap();
    let jsonl = path.with_extension("jsonl");
    let mut bytes = fs::read(&jsonl).unwrap();
    // As after a crash: the last line is missing, the one before is cut off.
    let last = bytes[..bytes.len() - 1].iter().rposition(|&b| b == b'\n');
    bytes.truncate(last.unwrap() - 10);
    fs::write(&jsonl, bytes).unwrap();
    fs::remove_file(&path).unwrap();
    log::tidy(&f.logs(), &f.file, 90).unwrap();
    let html = fs::read_to_string(&path).unwrap();
    assert!(html.contains("interrupted") && html.contains("1 lines of the log are incomplete"));
}

#[test]
fn only_old_logs_of_the_job_are_removed() {
    let f = Fixture::new();
    f.run(&RunControl::default());
    let dir = f.logs();
    let put = |name: &str, job: &Path, days: i64| {
        let t = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
        let line = serde_json::json!({"event": "start", "job_file": job, "started": t});
        fs::write(dir.join(format!("{name}.jsonl")), format!("{line}\n")).unwrap();
        fs::write(dir.join(format!("{name}.html")), "").unwrap();
    };
    let other = Path::new("/other/job.json");
    put("2020-01-01_000000_group_job", &f.file, 91);
    put("2020-01-02_000000_group_job", &f.file, 89);
    // The same file name, but another job: `group_job` and `group/job`.
    put("2020-01-03_000000_group_job", other, 91);
    // Not named by artsync, or without a readable first line.
    put("notes", &f.file, 91);
    fs::write(dir.join("2020-01-04_000000_group_job.jsonl"), "{\n").unwrap();
    fs::write(dir.join("2020-01-05_000000_group_job.html"), "").unwrap();
    let before = count(&dir);
    log::tidy(&dir, &f.file, 0).unwrap();
    assert_eq!(count(&dir), before);
    log::tidy(&dir, &f.file, 90).unwrap();
    assert_eq!(count(&dir), before - 2);
    assert!(!dir.join("2020-01-01_000000_group_job.jsonl").exists());
    assert!(!dir.join("2020-01-01_000000_group_job.html").exists());
}

#[test]
fn a_log_that_becomes_unwritable_is_reported() {
    // The size limit applies to the whole process, therefore a separate one.
    if std::env::var_os("LIMITED").is_none() {
        let out = std::process::Command::new("sh")
            .args(["-c", r#"trap '' XFSZ; ulimit -f 8; exec "$0" --exact a_log_that_becomes_unwritable_is_reported --nocapture"#])
            .arg(std::env::current_exe().unwrap())
            .env("LIMITED", "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{text}");
        return;
    }
    let f = Fixture::new();
    for i in 0..200 {
        fs::write(f.job.target.join(format!("old{i}")), "").unwrap();
    }
    let plan = plan_job(
        "job",
        &f.job,
        &PlanOptions::default(),
        &ScanControl::default(),
    )
    .unwrap();
    let log = RunLog::create(&f.logs(), &f.file, "job", &f.job).unwrap();
    log.plan(&plan).unwrap();
    let errors = std::sync::atomic::AtomicU32::new(0);
    let mut r = execute(
        &plan,
        &f.job,
        &Allow::default(),
        &RunControl::default(),
        &|e| {
            if log.event(&e).is_err() {
                errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        },
    )
    .unwrap();
    assert_eq!(errors.into_inner(), 1, "reported once");
    assert_eq!(r.done.delete_file.count, 200, "the run goes on");
    // Kept although the run itself was successful.
    assert!(log.finish(&mut r, false).is_some());
    assert_eq!(r.status(), RunStatus::Warnings);
    assert!(r.warnings[0].message.contains("the log is incomplete"));
}
