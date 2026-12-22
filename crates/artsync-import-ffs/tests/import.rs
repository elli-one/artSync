//! Import of the sample files against the golden files, and of invented special cases.

use std::fs;
use std::path::{Path, PathBuf};

use artsync_config::{CompareMethod, DeleteMode, Job, SymlinkMode, load_job, load_tree};
use artsync_import_ffs::{ConvertedJob, ImportError, Level, Outcome, convert, read_dir};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .canonicalize()
        .unwrap()
}

#[test]
fn samples_yield_the_golden_files() {
    let fixtures = fixtures();
    let import = read_dir(&fixtures.join("ffs-sample")).unwrap();
    assert!(import.failures.is_empty(), "{:?}", import.failures);
    assert_eq!(import.jobs.len(), 5);

    let out = tempfile::tempdir().unwrap();
    for j in &import.jobs {
        let mut j = j.clone();
        // The golden files contain the path relative to the fixtures.
        let file = j.job.imported_from.take().unwrap();
        assert!(file.is_absolute());
        j.job.imported_from = Some(file.strip_prefix(&fixtures).unwrap().to_owned());
        let expected = load_job(&j.path(&fixtures.join("ffs-expected"))).unwrap();
        assert_eq!(j.job, expected, "{}", j.id());
        assert_eq!(j.write(out.path(), false, false).unwrap(), Outcome::Created);
    }
    let ids = |dir: &Path| -> Vec<_> {
        let t = load_tree(dir);
        assert!(t.errors.is_empty(), "{:?}", t.errors);
        t.jobs.iter().map(|j| j.id()).collect()
    };
    assert_eq!(ids(out.path()), ids(&fixtures.join("ffs-expected")));

    // The recycle bin is the one deviation that affects deletions.
    for j in &import.jobs {
        let warned = j.messages.iter().any(|m| m.text.contains("recycle bin"));
        assert_eq!(warned, j.key != "NAS-development", "{}", j.id());
    }
}

const COMPARE: &str =
    "<Compare><Variant>TimeAndSize</Variant><Symlinks>Exclude</Symlinks></Compare>";
const MIRROR: &str =
    r#"<Differences LeftOnly="right" LeftNewer="right" RightNewer="right" RightOnly="right"/>"#;
const PAIR: &str = "<Pair><Left>/s</Left><Right>/t</Right></Pair>";

fn file(compare: &str, sync: &str, filter: &str, pairs: &str, more: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<FreeFileSync XmlType="GUI" XmlFormat="23">
{compare}<Synchronize>{sync}</Synchronize><Filter>{filter}</Filter>
<FolderPairs>{pairs}</FolderPairs>{more}</FreeFileSync>"#
    )
}

fn mirror(filter: &str, pairs: &str, more: &str) -> String {
    let sync = format!("{MIRROR}<DeletionPolicy>Permanent</DeletionPolicy>");
    file(COMPARE, &sync, filter, pairs, more)
}

fn env(name: &str) -> Option<String> {
    match name {
        "HOME" => Some("/home/me".into()),
        "USER" => Some("me".into()),
        _ => None,
    }
}

fn all(xml: &str) -> Vec<Result<ConvertedJob, ImportError>> {
    convert(xml, "job", Path::new("/ffs/job.ffs_gui"), &env).unwrap()
}

fn one(xml: &str) -> ConvertedJob {
    let mut r = all(xml);
    assert_eq!(r.len(), 1);
    r.remove(0).unwrap()
}

fn warnings(c: &ConvertedJob) -> Vec<&str> {
    c.messages
        .iter()
        .filter(|m| m.level == Level::Warning)
        .map(|m| m.text.as_str())
        .collect()
}

#[track_caller]
fn assert_warns(c: &ConvertedJob, part: &str) {
    assert!(
        warnings(c).iter().any(|w| w.contains(part)),
        "{part:?} not in {:?}",
        warnings(c)
    );
}

#[test]
fn a_plain_mirror_has_no_warnings() {
    let xml = mirror("", PAIR, "");
    let c = one(&xml);
    assert!(c.job.enabled);
    assert_eq!(warnings(&c), [""; 0]);
    assert_eq!(c.job.filter.include, ["*"]);
    // Byte order mark and Windows line ends.
    let windows = format!("\u{feff}{}", xml.replace('\n', "\r\n"));
    assert_eq!(one(&windows).job, c.job);
}

#[test]
fn compare_settings() {
    let with = |s: &str| {
        let sync = format!("{MIRROR}<DeletionPolicy>Permanent</DeletionPolicy>");
        one(&file(
            &format!("<Compare>{s}</Compare>"),
            &sync,
            "",
            PAIR,
            "",
        ))
    };
    let c = with(
        "<Variant>Size</Variant><Symlinks>Direct</Symlinks><IgnoreTimeShift>1, 2:00, 4:30</IgnoreTimeShift>",
    );
    assert_eq!(c.job.compare.method, CompareMethod::SizeOnly);
    assert_eq!(c.job.behaviour.symlinks, SymlinkMode::CopyLink);
    assert_eq!(c.job.compare.ignore_time_shift_hours, [1, 2]);
    assert_warns(&c, "\"4:30\"");
    let c = with("<Variant>Content</Variant><Symlinks>Follow</Symlinks>");
    assert_eq!(c.job.compare.method, CompareMethod::Hash);
    assert_eq!(c.job.behaviour.symlinks, SymlinkMode::Follow);
    assert_warns(&c, "by content");
    let c = with("<Variant>Magic</Variant>");
    assert!(!c.job.enabled);
}

#[test]
fn anything_but_a_mirror_is_disabled_and_does_not_delete() {
    let update =
        r#"<Differences LeftOnly="right" LeftNewer="right" RightNewer="none" RightOnly="none"/>"#;
    let two_way = "<Changes><Left Create=\"right\" Update=\"right\" Delete=\"right\"/><Right Create=\"left\" Update=\"left\" Delete=\"left\"/></Changes>";
    for rules in [update, two_way, "<Variant>TwoWay</Variant>", ""] {
        let sync = format!("{rules}<DeletionPolicy>Permanent</DeletionPolicy>");
        let c = one(&file(COMPARE, &sync, "", PAIR, ""));
        assert!(!c.job.enabled, "{rules}");
        assert_eq!(c.job.delete.mode, DeleteMode::Never, "{rules}");
        assert_warns(&c, "not a mirror");
    }
    // Older formats name the variant.
    let sync = "<Variant>Mirror</Variant><DeletionPolicy>Permanent</DeletionPolicy>";
    assert!(one(&file(COMPARE, sync, "", PAIR, "")).job.enabled);
}

#[test]
fn deletion_policies() {
    let with = |s: &str| one(&file(COMPARE, &format!("{MIRROR}{s}"), "", PAIR, ""));
    let c = with(
        r#"<DeletionPolicy>Versioning</DeletionPolicy><VersioningFolder Style="TimeStamp-Folder" MaxAge="14">/v/%username%/</VersioningFolder>"#,
    );
    let d = &c.job.delete;
    assert_eq!(d.mode, DeleteMode::Versioned);
    assert_eq!(d.version_dir, Path::new("/v/me"));
    assert!(d.version_overwritten);
    assert_eq!(d.keep_days, 14);
    // Without a limit, FreeFileSync keeps old versions forever.
    let c = with(
        r#"<DeletionPolicy>Versioning</DeletionPolicy><VersioningFolder Style="Replace">/v</VersioningFolder>"#,
    );
    assert!(c.job.delete.keep_days > 10_000);

    let c = with("<DeletionPolicy>Shred</DeletionPolicy>");
    assert!(!c.job.enabled);
    assert_eq!(c.job.delete.mode, DeleteMode::Never);
}

#[test]
fn filters_of_file_and_pair_are_combined() {
    let pair = |filter: &str| {
        format!("<Pair><Left>/s</Left><Right>/t</Right><Filter>{filter}</Filter></Pair>")
    };
    let global = r#"<Include><Item>*</Item></Include><Exclude><Item>*.o</Item><Item>a | b</Item></Exclude><SizeMin Unit="Byte">5</SizeMin><SizeMax Unit="MB">2</SizeMax>"#;
    let local = r#"<Include><Item>docs/</Item></Include><Exclude><Item>*.o</Item><Item>c</Item></Exclude><SizeMin Unit="None">0</SizeMin><SizeMax Unit="KB">3</SizeMax>"#;
    let c = one(&mirror(global, &pair(local), ""));
    let f = &c.job.filter;
    assert_eq!(f.include, ["docs/"]);
    assert_eq!(f.exclude, ["*.o", "a", "b", "c"]);
    assert_eq!((f.size_min, f.size_max), (Some(5), Some(3072)));
    assert!(c.job.enabled);

    let c = one(&mirror(
        "<Include><Item>x/</Item></Include>",
        &pair("<Include><Item>y/</Item></Include>"),
        "",
    ));
    assert!(!c.job.enabled);
    assert_warns(&c, "cannot combine");

    let c = one(&mirror(
        r#"<TimeSpan Type="LastDays">7</TimeSpan>"#,
        PAIR,
        "",
    ));
    assert!(!c.job.enabled);
    assert_warns(&c, "by age");
}

#[test]
fn several_pairs_with_own_settings() {
    let pairs = format!(
        "{PAIR}<Pair><Left/><Right/></Pair><Pair><Left>/s2</Left><Right>/t2</Right><Synchronize>{MIRROR}<DeletionPolicy>RecycleBin</DeletionPolicy></Synchronize></Pair><Pair><Left>/s3</Left><Right>sftp://host/t3</Right></Pair>"
    );
    let jobs = all(&mirror("", &pairs, ""));
    assert_eq!(jobs.len(), 3);
    let (a, b) = (jobs[0].as_ref().unwrap(), jobs[1].as_ref().unwrap());
    assert_eq!(
        (a.job.name.as_str(), b.job.name.as_str()),
        ("job 1", "job 2")
    );
    assert_eq!(warnings(a).len(), 0);
    assert_warns(b, "recycle bin");
    assert!(jobs[2].as_ref().unwrap_err().to_string().contains("local"));
}

#[test]
fn macros_in_paths() {
    let with = |left: &str| {
        let pair = format!("<Pair><Left>{left}</Left><Right>/t</Right></Pair>");
        one(&mirror("", &pair, ""))
    };
    assert_eq!(with("%HOME%/a b/").job.source, Path::new("/home/me/a b"));
    assert_eq!(with("~/a").job.source, Path::new("/home/me/a"));
    let c = with("/a/100%/50% &amp; more");
    assert_eq!(c.job.source, Path::new("/a/100%/50% & more"));
    assert!(c.job.enabled);
    let c = with("/a/%Date%");
    assert!(!c.job.enabled);
    assert_warns(&c, "%Date%");
}

#[test]
fn commands_and_unknown_settings() {
    let c = one(&mirror(
        "",
        PAIR,
        r#"<PostSyncCommand Condition="Completion">sync</PostSyncCommand><Errors Ignore="true" Retry="3" Delay="7"/><Notes>hi</Notes><Shiny><Deep/></Shiny>"#,
    ));
    assert_eq!(c.job.hooks.post, ["sync"]);
    assert_eq!(c.job.behaviour.retry, 3);
    assert_eq!(c.job.behaviour.retry_delay_s, 7);
    assert_eq!(c.job.notes, "hi");
    assert_warns(&c, "<Shiny>");
    // It must not run in cases it was not meant for.
    let c = one(&mirror(
        "",
        PAIR,
        r#"<PostSyncCommand Condition="Errors">alarm</PostSyncCommand>"#,
    ));
    assert!(c.job.hooks.post.is_empty() && c.job.hooks.post_success.is_empty());
    assert_eq!(c.job.hooks.post_error, ["alarm"]);
    let c = one(&mirror(
        "",
        PAIR,
        r#"<PostSyncCommand Condition="Success">snap</PostSyncCommand>"#,
    ));
    assert_eq!(c.job.hooks.post_success, ["snap"]);
    let c = one(&mirror(
        "",
        PAIR,
        r#"<PostSyncCommand Condition="Sometimes">what</PostSyncCommand>"#,
    ));
    assert!(c.job.hooks.is_empty());
    assert_warns(&c, "what");
    let c = one(&mirror("", PAIR, "").replace("\"23\"", "\"17\""));
    assert_warns(&c, "format 17");
}

#[test]
fn a_broken_file_does_not_stop_the_others() {
    let d = tempfile::tempdir().unwrap();
    let put = |name: &str, text: &str| {
        let p = d.path().join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    let good = mirror("", PAIR, "");
    put("G/broken.ffs_gui", "<FreeFileSync");
    put("G/other.ffs_gui", "<GlobalSettings/>");
    put("G/same.ffs_gui", &mirror("", &PAIR.replace("/t", "/s"), ""));
    put("G/good.ffs_gui", &good);
    put("G/Sub/both.ffs_gui", "broken, but not used");
    put("G/Sub/both.ffs_batch", &good.replace("GUI", "BATCH"));
    put("G/readme.txt", "ignored");
    put("group.ffs_gui", &good);
    put("two.FFS_GUI", &mirror("", &PAIR.repeat(2), ""));

    let import = read_dir(d.path()).unwrap();
    let mut ids: Vec<_> = import.jobs.iter().map(|j| j.id()).collect();
    ids.sort();
    assert_eq!(ids, ["G/Sub/both", "G/good", "two/two-1", "two/two-2"]);
    let mut failed: Vec<_> = import
        .failures
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_str().unwrap())
        .collect();
    failed.sort_unstable();
    assert_eq!(
        failed,
        [
            "broken.ffs_gui",
            "group.ffs_gui",
            "other.ffs_gui",
            "same.ffs_gui"
        ]
    );
    let both = import.jobs.iter().find(|j| j.key == "both").unwrap();
    assert!(both.file.ends_with("both.ffs_batch"));
    assert!(both.messages.iter().any(|m| m.text.contains(".ffs_batch")));
    assert!(read_dir(&d.path().join("missing")).is_err());
}

#[test]
fn existing_jobs_are_kept_unless_told_otherwise() {
    let d = tempfile::tempdir().unwrap();
    let import = read_dir(&fixtures().join("ffs-sample/NAS-Backup")).unwrap();
    let j = &import.jobs[0];
    let write = |overwrite, dry_run| j.write(d.path(), overwrite, dry_run).unwrap();
    assert_eq!(write(false, true), Outcome::Created);
    assert!(!j.path(d.path()).exists());
    assert_eq!(write(false, false), Outcome::Created);
    assert_eq!(write(true, false), Outcome::Unchanged);

    let mine = Job::new("edited by hand", "/a", "/b");
    artsync_config::save_job(&j.path(d.path()), &mine).unwrap();
    assert_eq!(write(false, false), Outcome::Kept);
    assert_eq!(write(true, true), Outcome::Overwritten);
    assert_eq!(load_job(&j.path(d.path())).unwrap(), mine);
    assert_eq!(write(true, false), Outcome::Overwritten);
    assert_eq!(load_job(&j.path(d.path())).unwrap(), j.job);
}
