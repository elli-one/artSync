//! `artsync plan` as a user calls it.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use artsync_config::{Job, save_job};

fn artsync(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_artsync"))
        .args(args)
        // Not the history of the user who runs the tests.
        .env("XDG_STATE_HOME", "/nonexistent")
        .env("XDG_DATA_HOME", "/nonexistent")
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn setup(root: &Path) -> String {
    for d in ["s/sub", "t"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::write(root.join("s/sub/new\x1b[31m.txt"), "hello").unwrap();
    fs::write(root.join("s/keep"), "x").unwrap();
    fs::copy(root.join("s/keep"), root.join("t/keep")).unwrap();
    fs::write(root.join("t/old"), "bye").unwrap();
    let mut job = Job::new("My job", root.join("s"), root.join("t"));
    job.safety.max_delete_percent = 100;
    save_job(&root.join("jobs/NAS/my-job.json"), &job).unwrap();
    root.join("jobs").to_str().unwrap().to_owned()
}

#[test]
fn text_output() {
    let d = tempfile::tempdir().unwrap();
    let jobs = setup(d.path());
    let o = artsync(&["plan", "NAS/my-job", "--dir", &jobs]);
    let text = stdout(&o);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(text.contains("mkdir      sub/\n"), "{text}");
    // Control characters in names do not reach the terminal.
    assert!(
        text.contains("copy       sub/new\\u{1b}[31m.txt  (5 B)\n"),
        "{text}"
    );
    assert!(text.contains("delete     old  (3 B)\n"), "{text}");
    assert!(!text.contains("dir time"), "{text}");
    assert!(!text.contains('\x1b'), "{text}");
    assert!(d.path().join("t/old").exists());
    assert!(!d.path().join("t/sub").exists());

    let all = stdout(&artsync(&["plan", "NAS/my-job", "--dir", &jobs, "--all"]));
    assert!(all.contains("dir time   sub/\n"), "{all}");
    let sum = stdout(&artsync(&["plan", "My job", "--dir", &jobs, "--summary"]));
    assert!(!sum.contains("sub/") && sum.contains("copy new"), "{sum}");
}

#[test]
fn json_output() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path());
    let file = d.path().join("jobs/NAS/my-job.json");
    let o = artsync(&["plan", file.to_str().unwrap(), "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["job_name"], "My job");
    assert_eq!(v["summary"]["copy_new"]["bytes"], 5);
    assert_eq!(v["summary"]["equal"], 1);
    let old = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["rel_path"] == "old")
        .unwrap();
    assert_eq!(old["action"], "delete_file");
    assert_eq!(old["diff"], "only_target");
}

#[test]
fn exit_codes() {
    let d = tempfile::tempdir().unwrap();
    let jobs = setup(d.path());
    assert_eq!(
        artsync(&["plan", "nope", "--dir", &jobs]).status.code(),
        Some(2)
    );
    // An empty source is most likely one that is not mounted.
    fs::remove_dir_all(d.path().join("s")).unwrap();
    fs::create_dir(d.path().join("s")).unwrap();
    let o = artsync(&["plan", "NAS/my-job", "--dir", &jobs]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("warning: the source is empty"));
    fs::remove_dir(d.path().join("s")).unwrap();
    let o = artsync(&["plan", "NAS/my-job", "--dir", &jobs]);
    assert_eq!(o.status.code(), Some(2));
}
