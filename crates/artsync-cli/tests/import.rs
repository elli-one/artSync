//! `artsync import ffs` as a user calls it.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn artsync(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_artsync"))
        .args(args)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

const SAMPLES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/ffs-sample"
);

#[test]
fn import_into_the_default_directory() {
    let home = tempfile::tempdir().unwrap();
    let jobs = home.path().join(".config/artsync/jobs");

    let o = artsync(home.path(), &["import", "ffs", SAMPLES, "--dry-run"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(stdout(&o).contains("5 new, 0 overwritten"), "{o:?}");
    assert!(!jobs.exists());
    let state = home.path().join(".local/state/artsync");
    assert!(!state.exists());

    let text = stdout(&artsync(home.path(), &["import", "ffs", SAMPLES]));
    assert!(
        text.contains("new        USB-Backup/USB-photos\n"),
        "{text}"
    );
    assert_eq!(text.matches("recycle bin").count(), 4, "{text}");
    let report = fs::read_dir(&state)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let (shown, name) = text.rsplit_once("Report: ").unwrap();
    assert_eq!(name.trim_end(), report.to_str().unwrap());
    assert_eq!(fs::read_to_string(&report).unwrap(), shown);
    assert_eq!(text.matches("one_filesystem").count(), 1, "{text}");
    let list = stdout(&artsync(home.path(), &["list", "jobs"]));
    assert_eq!(list.lines().count(), 6, "{list}");

    let file = jobs.join("NAS-Backup/NAS-development.json");
    let edited = fs::read_to_string(&file)
        .unwrap()
        .replace("/mnt/nas", "/mnt/other");
    fs::write(&file, &edited).unwrap();
    let text = stdout(&artsync(home.path(), &["import", "ffs", SAMPLES]));
    assert!(
        text.contains("0 new, 0 overwritten, 4 unchanged, 1 kept"),
        "{text}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
}

#[test]
fn exit_codes() {
    let home = tempfile::tempdir().unwrap();
    let ffs = home.path().join("ffs");
    let arg = ffs.to_str().unwrap();
    assert_eq!(
        artsync(home.path(), &["import", "ffs", arg]).status.code(),
        Some(2)
    );
    fs::create_dir(&ffs).unwrap();
    let o = artsync(home.path(), &["import", "ffs", arg]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("No FreeFileSync jobs found."));
    fs::write(ffs.join("x.ffs_gui"), "<oops").unwrap();
    let o = artsync(home.path(), &["import", "ffs", arg]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("invalid XML"));
}
