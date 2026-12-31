//! Operates the window like a user, without a screen and only with temporary directories.
//! With `ARTSYNC_SCREENSHOTS=<directory>`, pictures of the views are saved there.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use artsync_config::{Job, OnConnect, Paths, When, job_file, load_job, load_tree, save_job};
use artsync_core::history;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use tempfile::TempDir;

use crate::app::{App, Request};
use artsync_core::engine::Series;
use artsync_core::task::{Origin, Phase};
use artsync_daemon::client::ServiceState;
use artsync_daemon::server::Service;

struct Window {
    dir: TempDir,
    h: Harness<'static, App>,
}

fn paths(dir: &Path) -> Paths {
    Paths {
        home: Some(dir.join("home")),
        config_dir: dir.join("config"),
        state_dir: dir.join("state"),
        data_dir: dir.join("share"),
        runtime_dir: None,
    }
}

impl Window {
    /// `prepare` creates jobs.
    fn new(prepare: impl FnOnce(&Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        prepare(dir.path());
        let paths = paths(dir.path());
        let mut builder = Harness::builder().with_size([1280.0, 760.0]);
        if screenshots().is_some() {
            builder = builder.wgpu();
        }
        let app = move |cc: &mut eframe::CreationContext<'_>| {
            App::new(paths, &cc.egui_ctx, Arc::default())
        };
        let mut h = builder.build_eframe(app);
        h.run_steps(3);
        Self { dir, h }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn app(&self) -> &App {
        self.h.state()
    }

    fn app_mut(&mut self) -> &mut App {
        self.h.state_mut()
    }

    fn job(&self, id: &str) -> PathBuf {
        self.path(&format!("config/jobs/{id}.json"))
    }

    fn request(&mut self, r: Request) {
        self.h.state_mut().handle(r);
        self.h.run_steps(2);
    }

    /// Lets time pass until `f` is true.
    fn until(&mut self, what: &str, f: impl Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f(self.app()) {
            assert!(Instant::now() < end, "waiting until {what}");
            std::thread::sleep(Duration::from_millis(1));
            self.h.step();
        }
        self.h.run_steps(3);
    }

    fn until_phase(&mut self, p: Phase) {
        self.until(&format!("{p:?}"), |a| {
            a.tasks.last().is_some_and(|t| t.phase() == p)
        });
    }

    fn click(&mut self, label: &str) {
        self.h.get_by_label(label).click();
        self.h.run_steps(3);
    }

    fn scroll_to(&mut self, label: &str) {
        self.h.get_by_label(label).scroll_to_me();
        // Scrolling is animated.
        self.h.run_steps(30);
    }

    fn click_containing(&mut self, label: &str) {
        self.h.get_by_label_contains(label).click();
        self.h.run_steps(3);
    }

    fn sees(&self, text: &str) -> bool {
        self.h.query_all_by_label_contains(text).next().is_some()
    }

    fn type_into(&mut self, label: &str, text: &str) {
        self.h.get_by_label(label).focus();
        self.h.run_steps(1);
        self.h.get_by_label(label).type_text(text);
        self.h.run_steps(3);
    }

    fn shot(&mut self, name: &str) {
        let Some(dir) = screenshots() else { return };
        self.h.run_steps(5);
        fs::create_dir_all(&dir).unwrap();
        let picture = self.h.render().unwrap();
        picture
            .save(Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }
}

/// Without asking.
fn series(files: Vec<PathBuf>, allow_hooks: bool) -> Request {
    let fingerprint = |f: &PathBuf| (f.clone(), load_job(f).unwrap().hooks.fingerprint());
    let approved = files.iter().filter(|_| allow_hooks).map(fingerprint);
    Request::RunSeries(Series {
        approved: approved.collect(),
        files,
        ask: false,
        parallel: false,
        origin: Origin::User,
    })
}

fn screenshots() -> Option<String> {
    std::env::var("ARTSYNC_SCREENSHOTS").ok()
}

/// A job with something to do: 2 new, 1 changed, 2 surplus files, and a folder.
fn example(dir: &Path, id: &str, change: impl FnOnce(&mut Job)) {
    let name = id.replace('/', "-");
    let (s, t) = (dir.join("data").join(&name), dir.join("backup").join(&name));
    for (p, content) in [
        (s.join("letter.txt"), "new"),
        (s.join("photos/2025/beach.jpg"), "new"),
        (s.join("changed.txt"), "longer than before"),
        (t.join("changed.txt"), "short"),
        (t.join("old.txt"), "old"),
        (t.join("trash/older.txt"), "old"),
    ] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }
    let mut job = Job::new(name, s, t);
    job.safety.max_delete_percent = 100;
    change(&mut job);
    let group: Vec<String> = id.split('/').map(str::to_owned).collect();
    let (key, group) = group.split_last().unwrap();
    let file = job_file(&paths(dir).jobs_dir(), group, key);
    save_job(&file, &job).unwrap();
}

#[test]
fn comparing_leaving_out_and_running() {
    let mut w = Window::new(|d| {
        example(d, "Daily/home", |_| {});
        example(d, "Daily/projects", |_| {});
        example(d, "NAS/Photos/archive", |j| j.enabled = false);
        example(d, "single", |_| {});
    });
    w.shot("jobs");
    w.click("Daily-home");
    w.click("Compare");
    w.until_phase(Phase::Done);
    assert!(w.sees("Nothing has been changed yet"));
    assert!(w.sees("Delete 3"));
    w.shot("plan");
    let target = w.path("backup/Daily-home");
    assert!(target.join("old.txt").exists());

    w.click("Tree");
    w.shot("tree");
    w.click("List");
    // Leave out the deletion of a file: the folder stays, too.
    w.h.get_by_label("trash/older.txt").click_secondary();
    w.h.run_steps(3);
    w.click("Leave out of this run");
    assert!(w.sees("Delete 1"));
    assert!(w.sees("Skipped 2"));
    w.shot("left-out");
    // What the user has seen is not asked about again, unless they want that.
    w.h.state_mut().ui_state.confirm_run = true;
    w.click("Run");
    assert!(w.sees("overwrites 1 and deletes 1 entries"));
    assert!(w.sees("2 entries are left out"));
    w.shot("confirm");
    w.click("Start");
    w.until("the run is finished", |a| {
        a.tasks.last().is_some_and(|t| !t.dry_run && !t.is_active())
    });
    assert!(w.sees("✔ success"));
    assert!(w.sees("Log discarded"));
    w.shot("result");
    assert!(!target.join("old.txt").exists());
    assert!(target.join("trash/older.txt").exists());
    assert_eq!(fs::read(target.join("letter.txt")).unwrap(), b"new");

    // The plan that was shown is what was executed; there was no second scan.
    assert!(!w.sees("compared again"));
    let runs = history::all_runs(&paths(w.dir.path()).history_file()).unwrap();
    assert_eq!((runs.len(), runs[0].deleted), (1, 1));
    w.click("Jobs");
    w.until("the job list knows the run", |a| {
        !a.data.last_runs.is_empty()
    });
    assert!(w.sees("✔ success"));
}

#[test]
fn an_outdated_plan_is_not_executed() {
    let mut w = Window::new(|d| example(d, "a", |_| {}));
    let file = w.job("a");
    w.request(Request::Compare {
        file: file.clone(),
        delete_first: false,
    });
    w.until_phase(Phase::Done);
    let task = Arc::clone(&w.app().tasks[0]);
    // The job is changed after the comparison.
    let mut job = load_job(&file).unwrap();
    job.filter.exclude = vec!["letter.txt".into()];
    save_job(&file, &job).unwrap();
    w.until("the change is noticed", |a| {
        !a.data.tree.jobs[0].job.filter.exclude.is_empty()
    });
    w.request(Request::Run {
        file,
        compared: Some((task.id, Default::default())),
        delete_first: false,
    });
    w.until_phase(Phase::Asking);
    assert!(w.sees("compared again, because the job was changed"));
    assert!(!w.path("backup/a/letter.txt").exists());
    w.click("Cancel");
    w.until_phase(Phase::Done);
    assert!(w.sees("nothing was changed"));
    assert!(w.path("backup/a/old.txt").exists());
}

#[test]
fn many_deletions_have_to_be_typed() {
    let mut w = Window::new(|d| example(d, "a", |j| j.safety.max_delete_percent = 10));
    w.click("a");
    w.click("Run");
    w.until_phase(Phase::Asking);
    w.click("Run");
    w.shot("deletions");
    w.click("Start");
    assert_eq!(w.app().tasks[0].phase(), Phase::Asking);
    w.type_into("Type 3 to confirm the deletions:", "2");
    w.click("Start");
    assert_eq!(w.app().tasks[0].phase(), Phase::Asking);
    w.click("Back");
    w.click("Run");
    w.type_into("Type 3 to confirm the deletions:", "3");
    w.click("Start");
    w.until_phase(Phase::Done);
    assert!(!w.path("backup/a/old.txt").exists());
}

#[test]
fn commands_are_shown_before_they_are_executed() {
    let mut w = Window::new(|d| {
        let mark = d.join("mark");
        example(d, "a", |j| {
            j.hooks.pre = vec![format!("echo pre >> {}", mark.display())];
            j.hooks.post_success = vec![format!("echo good >> {}", mark.display())];
        });
    });
    w.h.state_mut().ui_state.confirm_run = true;
    w.click("a");
    w.click("Run");
    w.until_phase(Phase::Asking);
    assert!(w.sees("before the scan:"));
    assert!(!w.path("mark").exists());
    w.shot("commands");
    w.click("Execute them");
    w.until("the plan is shown", |a| {
        let s = a.tasks[0].state();
        s.phase == Phase::Asking && s.plan.is_some()
    });
    assert_eq!(fs::read_to_string(w.path("mark")).unwrap(), "pre\n");
    w.click("Run");
    w.click("Start");
    w.until_phase(Phase::Done);
    assert_eq!(fs::read_to_string(w.path("mark")).unwrap(), "pre\ngood\n");
}

#[test]
fn running_all_jobs_without_asking() {
    let mut w = Window::new(|d| {
        example(d, "G/a", |_| {});
        example(d, "G/b", |j| j.safety.max_delete_percent = 10);
        example(d, "G/c", |j| j.hooks.pre = vec!["true".into()]);
        example(d, "G/d", |j| j.enabled = false);
        example(d, "G/e", |_| {});
    });
    let select_all = egui::Modifiers::COMMAND;
    w.h.key_press_modifiers(select_all, egui::Key::A);
    w.h.run_steps(3);
    // There are commands that nobody has approved.
    w.click("Run selected (5)");
    assert!(w.sees("4 jobs. 1 are disabled"));
    w.click("Run without asking");
    w.shot("series");
    w.click("Start");
    w.until("all are finished", |a| {
        a.tasks.len() == 4 && a.tasks.iter().all(|t| !t.is_active())
    });
    let copied = |n: &str| w.path(&format!("backup/G-{n}/letter.txt")).exists();
    // Too many deletions, and commands that were not allowed.
    assert_eq!(
        ["a", "b", "c", "d", "e"].map(copied),
        [true, false, false, false, true]
    );
    assert!(w.sees("not started"));
    w.click("G");
    assert!(!w.sees("G-a"));
}

#[test]
fn stopping_and_quitting() {
    let mut w = Window::new(|d| {
        example(d, "a", |j| {
            j.hooks.pre = vec!["sleep 60".into()];
            j.hooks.post = vec![format!("touch {}", d.join("post").display())];
        });
        example(d, "b", |_| {});
    });
    let files = vec![w.job("a"), w.job("b")];
    w.request(series(files, true));
    w.until("the command is running", |a| {
        a.tasks[0].phase() == Phase::Commands
    });
    assert!(w.sees("running commands") && w.sees("queued"));
    w.app().tasks[1].stop();
    w.app().tasks[0].stop();
    w.until("both have ended", |a| {
        a.tasks.iter().all(|t| !t.is_active())
    });
    // The commands at the end are executed nevertheless.
    assert!(w.path("post").exists());
    assert!(!w.path("backup/a/letter.txt").exists());
    assert!(!w.path("backup/b/letter.txt").exists());
}

#[test]
fn creating_and_editing_a_job() {
    let mut w = Window::new(|_| {});
    assert!(w.sees("There are no jobs yet"));
    w.shot("welcome");
    w.click("Create a job");
    let (s, t) = (w.path("s"), w.path("t"));
    w.type_into("File name", "new-job");
    w.type_into("Group", "NAS/Photos");
    assert!(w.sees("The new group NAS/Photos will be created"));
    w.type_into("Name", "My photos");
    w.type_into("Source", s.to_str().unwrap());
    assert!(w.sees("target must be an absolute path"));
    w.type_into("Target", t.to_str().unwrap());
    w.type_into("Exclude", "*.tmp\n/cache/\n");
    w.shot("editor");
    w.click("Create");
    let file = w.job("NAS/Photos/new-job");
    let job = load_job(&file).unwrap();
    assert_eq!((job.name.as_str(), &job.source), ("My photos", &s));
    assert_eq!(job.filter.exclude, ["*.tmp", "/cache/"]);

    // Something else changes the file in the meantime.
    let mut other = job.clone();
    other.notes = "from outside".into();
    save_job(&file, &other).unwrap();
    w.type_into("Name", " 2");
    w.click("Save");
    assert!(w.sees("The job file was changed"));
    assert_eq!(load_job(&file).unwrap(), other);
    w.click("Load the file, discard my changes");
    w.type_into("Name", " 3");
    w.click("Save");
    let job = load_job(&file).unwrap();
    assert!(
        job.name.contains('3') && !job.name.contains('2'),
        "{}",
        job.name
    );
    assert_eq!(job.notes, "from outside");
}

#[test]
fn creating_groups() {
    let mut w = Window::new(|d| {
        example(d, "B/b", |_| {});
        example(d, "D/d", |_| {});
    });
    w.click("New group");
    w.type_into("Group name", "Old disks");
    w.shot("new-group");
    w.click("Create and add a job");
    // The editor is open, and the group is already chosen.
    let (s, t) = (w.path("s"), w.path("t"));
    w.type_into("File name", "disk-1");
    w.type_into("Name", "Disk 1");
    w.type_into("Source", s.to_str().unwrap());
    w.type_into("Target", t.to_str().unwrap());
    assert!(!w.sees("will be created"));
    w.click("Create");
    assert!(w.job("Old disks/disk-1").exists());
    w.request(Request::CloseTab);

    // Groups without jobs are shown where they belong.
    w.click("New group");
    w.type_into("Group name", "C");
    w.click("Create");
    w.h.get_by_label("Old disks").click_secondary();
    w.h.run_steps(3);
    w.shot("group-menu");
    w.click("New group here…");
    w.type_into("Group name", "2019");
    w.click("Create");
    let y = |w: &Window, name: &str| w.h.get_by_label(name).rect().top();
    let rows = ["B", "C", "D", "Old disks", "Disk 1", "2019"];
    assert!(rows.map(|r| y(&w, r)).is_sorted(), "{rows:?}");
    w.shot("empty-groups");
    assert!(w.path("config/jobs/Old disks/2019").is_dir());

    w.click("New group");
    w.type_into("Group name", "C");
    w.click("Create");
    assert!(w.sees("there is already a group"));
    w.click("Cancel");

    w.h.get_by_label("C").click_secondary();
    w.h.run_steps(3);
    w.click("Delete empty group…");
    w.h.get_all_by_label("Delete").last().unwrap().click();
    w.h.run_steps(3);
    assert!(!w.path("config/jobs/C").exists());
    assert!(w.h.query_by_label("C").is_none());
}

#[test]
fn opening_a_job_in_the_editor_changes_nothing() {
    let mut w = Window::new(|d| {
        example(d, "a", |j| {
            // What a line of text cannot show.
            j.hooks.post = vec!["if true; then\n  echo 1\nfi".into(), String::new()];
            j.filter.exclude = vec![" leading space".into()];
            j.filter.size_max = Some(5);
        });
    });
    let file = w.job("a");
    let before = load_job(&file).unwrap();
    w.request(Request::Edit(file.clone()));
    w.type_into("Notes", "note");
    w.click("Save");
    let after = load_job(&file).unwrap();
    assert_eq!(after.notes, "note");
    assert_eq!(
        after,
        Job {
            notes: "note".into(),
            ..before
        }
    );
}

const FFS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<FreeFileSync XmlType="GUI" XmlFormat="23">
<Compare><Variant>TimeAndSize</Variant><Symlinks>Exclude</Symlinks></Compare>
<Synchronize><Differences LeftOnly="right" LeftNewer="right" RightNewer="right" RightOnly="right"/></Synchronize>
<Filter></Filter><FolderPairs><Pair><Left>/s</Left><Right>/t</Right></Pair></FolderPairs>
</FreeFileSync>"#;

#[test]
fn importing() {
    let mut w = Window::new(|d| {
        let ffs = d.join("ffs/NAS");
        fs::create_dir_all(&ffs).unwrap();
        fs::write(ffs.join("photos.ffs_gui"), FFS).unwrap();
    });
    w.click("Import from FreeFileSync…");
    let folder = w.path("ffs");
    w.type_into("Folder", folder.to_str().unwrap());
    w.click("Preview");
    w.until("the preview is shown", |a| !a.tabs.is_empty());
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(10));
        w.h.step();
    }
    assert!(w.sees("NAS/photos"));
    w.shot("import");
    assert!(!w.job("NAS/photos").exists());
    w.click("Import 1 job");
    assert!(w.job("NAS/photos").exists());
    assert!(w.sees("Done: 1 new"));
    let reports = fs::read_dir(w.path("state")).unwrap().flatten();
    assert_eq!(
        reports
            .filter(|e| e.file_name().to_string_lossy().starts_with("import-"))
            .count(),
        1
    );
}

#[test]
fn the_history_shows_problems() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        // Cannot be read, unless the test runs as root.
        use std::os::unix::fs::PermissionsExt;
        let f = d.join("data/a/letter.txt");
        fs::set_permissions(f, fs::Permissions::from_mode(0o000)).unwrap();
    });
    if fs::read(w.path("data/a/letter.txt")).is_ok() {
        return;
    }
    let file = w.job("a");
    w.request(series(vec![file], false));
    w.until_phase(Phase::Done);
    w.click("History");
    assert!(w.sees("✖ failed"));
    w.click_containing("✖ failed");
    assert!(w.sees("error: letter.txt"));
    assert!(w.sees("Open log"));
    w.shot("history");
}

#[test]
fn a_large_plan_stays_responsive() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        for i in 0..20_000 {
            let dir = d.join(format!("data/a/{}", i % 100));
            if i < 100 {
                fs::create_dir(&dir).unwrap();
            }
            fs::write(dir.join(i.to_string()), "").unwrap();
        }
    });
    w.click("a");
    w.click("Compare");
    w.until_phase(Phase::Done);
    let clock = Instant::now();
    for _ in 0..20 {
        w.h.step();
    }
    // Without a list that only creates the visible rows, it would take minutes.
    assert!(
        clock.elapsed() < Duration::from_secs(5),
        "{:?}",
        clock.elapsed()
    );
    w.click("Tree");
    w.type_into("Search", "BEACH");
    assert!(w.sees("photos/") && w.sees("beach.jpg") && !w.sees("letter.txt"));
    // Space and numbers are calculated again with every choice.
    w.h.get_by_label_contains("beach.jpg").click_secondary();
    w.h.run_steps(3);
    let clock = Instant::now();
    w.click("Leave out of this run");
    let time = clock.elapsed();
    println!("leaving out: {time:?}");
    assert!(time < Duration::from_secs(2), "{time:?}");
    assert!(w.sees("1 entry left out"));
}

#[test]
fn pausing_and_stopping() {
    for stop in [false, true] {
        let mut w = Window::new(|d| {
            example(d, "a", |j| j.behaviour.parallel_copies = 1);
            let content = vec![1; 32 << 20];
            // Enough that the copying is not over before the click.
            for i in 0..24 {
                fs::write(d.join(format!("data/a/large-{i}")), &content).unwrap();
            }
        });
        w.request(series(vec![w.job("a")], false));
        w.request(Request::Show(w.job("a")));
        w.until_phase(Phase::Running);
        w.click("Pause");
        let bytes = |w: &Window| w.app().tasks[0].progress().unwrap().bytes;
        // The thread that copies notices it between two blocks.
        std::thread::sleep(Duration::from_millis(300));
        w.h.run_steps(2);
        let before = bytes(&w);
        w.shot("paused");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(bytes(&w), before);
        w.click(if stop { "Stop" } else { "Continue" });
        w.until_phase(Phase::Done);
        assert!(w.sees(if stop { "aborted" } else { "✔ success" }));
        assert_eq!(w.path("backup/a/old.txt").exists(), stop);
        assert_eq!(w.path("backup/a/large-9").exists(), !stop);
    }
}

#[test]
fn folders_in_the_tree_stand_for_their_contents() {
    let mut w = Window::new(|d| example(d, "a", |_| {}));
    w.click("a");
    w.click("Compare");
    w.until_phase(Phase::Done);
    w.click("Tree");
    let menu = |w: &mut Window, row: &str, entry: &str| {
        w.h.get_by_label_contains(row).click_secondary();
        w.h.run_steps(3);
        w.click(entry);
    };
    menu(&mut w, "photos/", "Leave out of this run");
    w.shot("tree-left-out");
    assert!(w.sees("New 1") && w.sees("Skipped 3"));
    // Including the file needs both folders.
    menu(&mut w, "beach.jpg", "Include again");
    assert!(w.sees("New 4") && w.sees("Skipped 0"));
    menu(&mut w, "older.txt", "Leave out of this run");
    assert!(w.sees("Delete 1") && w.sees("Skipped 2"));
    menu(&mut w, "trash/", "Include again");
    assert!(w.sees("Delete 3") && w.sees("Skipped 0"));
    w.click_containing("⏷ photos/");
    assert!(!w.sees("beach.jpg"));
}

#[test]
fn unsaved_changes_are_not_lost() {
    let mut w = Window::new(|d| example(d, "a", |_| {}));
    w.request(Request::Edit(w.job("a")));
    w.type_into("Name", "x");
    w.click("Close");
    assert!(w.sees("Discard your changes?"));
    w.click("Back");
    assert_eq!(w.app().tabs.len(), 1);
    w.click("Close");
    w.click("Discard");
    assert!(w.app().tabs.is_empty());
    assert_eq!(load_job(&w.job("a")).unwrap().name, "a");
}

impl Window {
    fn close(&mut self) {
        let input = self.h.input_mut();
        let id = input.viewport_id;
        let viewport = input.viewports.entry(id).or_default();
        viewport.events.push(eframe::egui::ViewportEvent::Close);
        self.h.step();
        let viewport = self.h.input_mut().viewports.entry(id).or_default();
        viewport.events.clear();
        self.h.run_steps(3);
    }
}

#[test]
fn quitting_during_a_run() {
    for by_signal in [false, true] {
        let mut w = Window::new(|d| {
            example(d, "a", |j| {
                j.hooks.pre = vec!["sleep 60".into()];
                j.hooks.post = vec![format!("touch {}", d.join("post").display())];
            });
        });
        w.request(series(vec![w.job("a")], true));
        w.until("the command is running", |a| {
            a.tasks[0].phase() == Phase::Commands
        });
        if by_signal {
            w.app()
                .quit
                .store(true, std::sync::atomic::Ordering::Relaxed);
        } else {
            w.close();
            assert!(!w.app().quitting && w.app().tasks[0].is_active());
            w.click("Continue working");
            assert!(!w.sees("Quit artsync?"));
            w.close();
            w.click("Stop and quit");
        }
        w.until("the run has ended", |a| !a.tasks[0].is_active());
        assert!(w.app().quitting);
        assert!(w.path("post").exists());
        assert!(!w.path("backup/a/letter.txt").exists());
    }
}

/// The window must not stay until a slow disk has written everything.
#[test]
fn closing_while_the_device_is_writing() {
    let mut w = Window::new(|d| {
        example(d, "a", |j| j.behaviour.parallel_copies = 1);
        for i in 0..24 {
            fs::write(d.join(format!("data/a/large-{i}")), vec![1; 32 << 20]).unwrap();
        }
    });
    w.request(series(vec![w.job("a")], false));
    w.until_phase(Phase::Running);
    let task = Arc::clone(&w.app().tasks[0]);
    // Keeps the run where it is, as a device would.
    task.pause(true);
    let set = |on| {
        let run = task.state().run.clone().unwrap();
        run.syncing.store(on, std::sync::atomic::Ordering::Relaxed);
    };
    set(true);
    // It looks like a run that is still in progress.
    let progress = task.progress().unwrap();
    assert!(progress.is_finishing && progress.percent() < 100);
    w.close();
    assert!(w.app().quitting && !w.sees("Quit artsync?"));
    assert!(task.is_active() && !task.is_stopping());
    assert_eq!(w.app().finishing.lock().unwrap().len(), 1);
    set(false);
    task.stop();
    w.until("the run has ended", |a| !a.tasks[0].is_active());
}

#[test]
fn several_runs_have_a_bar_each() {
    let mut w = Window::new(|d| {
        for id in ["G/a", "G/b"] {
            example(d, id, |j| j.behaviour.parallel_copies = 1);
            let data = d.join("data").join(id.replace('/', "-"));
            for i in 0..24 {
                fs::write(data.join(format!("large-{i}")), vec![1; 16 << 20]).unwrap();
            }
        }
        // Both targets are on the same device.
        let settings = r#"{"queue": {"max_parallel": 2, "per_device": 2}}"#;
        fs::write(d.join("config/settings.json"), settings).unwrap();
    });
    let files = vec![w.job("G/a"), w.job("G/b")];
    w.request(Request::RunSeries(Series {
        files,
        ask: false,
        approved: std::collections::BTreeMap::new(),
        parallel: true,
        origin: Origin::User,
    }));
    w.until("both are running", |a| {
        let running = a.tasks.iter().filter(|t| t.phase() == Phase::Running);
        running.count() == 2
    });
    w.app().tasks.iter().for_each(|t| t.pause(true));
    w.until("both have stopped copying", |a| {
        a.tasks.iter().all(|t| t.state().paused.is_some())
    });
    w.h.run_steps(2);
    assert!(w.sees("2 running · "));
    let bars = w.h.query_all_by_label_contains(" % · paused");
    assert_eq!(bars.count(), 2);
    w.shot("two-runs");
    // The group shows it for its jobs if it is closed.
    w.click("G");
    assert!(!w.sees("G-a") && w.sees("2 running · "));
    w.request(Request::Edit(w.job("G/a")));
    w.shot("editor-symbol");
    w.app().tasks.iter().for_each(|t| t.stop());
    w.until("they have ended", |a| {
        a.tasks.iter().all(|t| !t.is_active())
    });
}

#[test]
fn quitting_with_unsaved_changes() {
    let mut w = Window::new(|d| example(d, "a", |_| {}));
    w.request(Request::Edit(w.job("a")));
    w.type_into("Name", "x");
    w.close();
    assert!(w.sees("have not been saved") && !w.app().quitting);
    w.click("Quit");
    assert!(w.app().quitting);
}

#[test]
fn excluding_permanently() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
    });
    let file = w.job("a");
    let excluded = |f: &Path| load_job(f).unwrap().filter.exclude;
    w.click("a");
    w.click("Compare");
    w.until_phase(Phase::Done);
    let menu = |w: &mut Window, row: &str| {
        w.h.get_by_label_contains(row).click_secondary();
        w.h.run_steps(3);
        w.click("Exclude permanently…");
    };
    menu(&mut w, "beach.jpg");
    assert!(w.sees("Matches 1 change of this plan"));
    w.shot("rule");
    w.click("Cancel");
    assert!(excluded(&file).is_empty());

    menu(&mut w, "beach.jpg");
    w.click("Everything with this extension: *.jpg");
    // Something else changes the job in the meantime; that is kept.
    let mut job = load_job(&file).unwrap();
    job.notes = "from outside".into();
    save_job(&file, &job).unwrap();
    w.click("Add rule");
    assert_eq!(excluded(&file), ["*.jpg"]);
    assert_eq!(load_job(&file).unwrap().notes, "from outside");
    assert!(w.sees("The filter was changed after this comparison"));
    assert!(w.sees("Skipped 1"));
    w.shot("rule-added");

    // A folder in the root that would be deleted.
    w.click("Tree");
    menu(&mut w, "trash/");
    assert!(w.sees("Matches 2 changes of this plan"));
    w.click("Add rule");
    assert_eq!(excluded(&file), ["*.jpg", "trash/**"]);
    w.until("the change is noticed", |a| {
        a.data.tree.jobs[0].job.filter.exclude.len() == 2
    });
    w.click("Compare again");
    w.until_phase(Phase::Done);
    assert!(!w.sees("beach.jpg") && !w.sees("older.txt") && !w.sees("The filter was changed"));
    assert!(w.sees("Delete 1"));
}

#[test]
fn leaving_out_folders_until_there_is_enough_space() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        // Larger than any disk, but takes no space.
        for p in ["big/x/one.bin", "big/x/two.bin", "big/three.bin"] {
            let p = d.join("data/a").join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::File::create(p).unwrap().set_len(7 << 40).unwrap();
        }
    });
    let file = w.job("a");
    w.click("a");
    w.click("Compare");
    w.until_phase(Phase::Done);
    w.shot("space-missing");
    assert!(w.sees("Space: 21.00 TiB needed") && w.sees("too little"));
    assert!(w.sees("about this plan"));
    let menu = |w: &mut Window, row: &str| {
        w.h.get_by_label_contains(row).click_secondary();
        w.h.run_steps(3);
    };
    menu(&mut w, "one.bin");
    w.click_containing("Leave out folder");
    w.shot("folder-menu");
    w.click("big/x");
    assert!(w.sees("3 entries left out"));
    assert!(w.sees("Space: 7.00 TiB needed") && w.sees("too little"));

    // The rest permanently, with the folder above.
    menu(&mut w, "one.bin");
    w.click("Exclude permanently…");
    w.click("Everything in the folder");
    assert!(w.sees("Matches 3 changes of this plan"));
    w.shot("rule-folder");
    w.h.get_by_role(eframe::egui::accesskit::Role::ComboBox)
        .click();
    w.h.run_steps(3);
    w.click("big");
    w.click("Add rule");
    let exclude = load_job(&file).unwrap().filter.exclude;
    assert_eq!(exclude, ["big/**"]);
    assert!(w.sees("✔ enough") && !w.sees("too little"));
    assert!(!w.sees("about this plan"));
    w.shot("space-enough");
}

#[test]
fn comparing_contents_and_verifying() {
    let mut w = Window::new(|d| {
        example(d, "a", |j| {
            j.compare.method = artsync_config::CompareMethod::Hash;
            j.behaviour.verify = true;
        });
        // The same size and time, but damaged.
        let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (dir, text) in [("data/a", "good"), ("backup/a", "goXd")] {
            let p = d.join(dir).join("damaged.txt");
            fs::write(&p, text).unwrap();
            let f = fs::File::options().write(true).open(p).unwrap();
            f.set_modified(time).unwrap();
        }
    });
    w.click("a");
    w.click("Compare");
    w.until_phase(Phase::Done);
    assert!(w.sees("damaged.txt") && w.sees("contents"));
    w.click_containing("about this plan");
    assert!(w.sees("one side may be damaged"));
    w.shot("contents");
    w.click("Run");
    assert!(
        w.h.query_all_by_label_contains("one side may be damaged")
            .count()
            > 1
    );
    w.click("Back");
    w.request(series(vec![w.job("a")], false));
    w.until("the run is finished", |a| {
        let done = |t: &Arc<artsync_core::task::Task>| {
            matches!(&t.state().done, Some(artsync_core::task::Done::Finished { report, .. }) if report.verified > 0)
        };
        a.tasks.iter().any(done)
    });
    let text = fs::read_to_string(w.path("backup/a/damaged.txt")).unwrap();
    assert_eq!(text, "good");
}

#[test]
fn a_new_rule_applies_to_the_plan_that_is_waiting() {
    let mut w = Window::new(|d| {
        example(d, "a", |j| {
            j.filter.syntax = artsync_config::FilterSyntax::Ffs;
            j.filter.delete_excluded_in_target = true;
        });
    });
    w.h.state_mut().ui_state.confirm_run = true;
    w.click("a");
    w.click("Run");
    w.until_phase(Phase::Asking);
    w.h.get_by_label("trash/older.txt").click_secondary();
    w.h.run_steps(3);
    w.click("Exclude permanently…");
    assert!(w.sees("This job deletes excluded entries in the target"));
    w.click("Everything named older.txt, in any folder");
    w.click("Add rule");
    assert_eq!(
        load_job(&w.job("a")).unwrap().filter.exclude,
        ["*/older.txt"]
    );
    assert!(w.sees("is left out of this run"));
    w.click("Run");
    w.click("Start");
    w.until_phase(Phase::Done);
    assert!(w.path("backup/a/trash/older.txt").exists());
    assert!(!w.path("backup/a/old.txt").exists());
}

#[test]
fn the_service_runs_the_jobs() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        example(d, "b", |j| {
            j.hooks.pre = vec!["sleep 60".into()];
        });
    });
    w.until("there is no service", |a| {
        a.service() == ServiceState::Absent
    });
    assert!(w.sees("service not running"));
    let service = Service::new(paths(w.dir.path())).unwrap().unwrap();
    service.listen().unwrap();
    w.until("the service is there", |a| {
        a.service() == ServiceState::Connected
    });
    w.request(Request::Show(w.job("a")));
    w.until_phase(Phase::Done);
    assert!(w.app().tasks[0].is_mirror());
    assert!(w.sees("letter.txt"));
    w.click("Run");
    w.until("the run has ended", |a| {
        !a.tasks[0].dry_run && !a.tasks[0].is_active()
    });
    assert!(w.path("backup/a/letter.txt").exists());
    assert!(!w.path("backup/a/old.txt").exists());
    w.shot("service-run");

    // Closing the tab releases the plan there, too.
    w.request(Request::Compare {
        file: w.job("a"),
        delete_first: false,
    });
    w.until("it is compared", |a| {
        a.tasks[0].dry_run && !a.tasks[0].is_active()
    });
    assert!(service.engine.tasks()[0].state().plan.is_some());
    w.request(Request::CloseTab);
    w.until("the plan is released", |_| {
        service.engine.tasks()[0].state().plan.is_none()
    });

    // Goes on without the window.
    w.request(series(vec![w.job("b")], true));
    w.until("the command is running", |a| {
        a.tasks.iter().any(|t| t.phase() == Phase::Commands)
    });
    w.app()
        .quit
        .store(true, std::sync::atomic::Ordering::Relaxed);
    w.h.run_steps(5);
    assert!(service.engine.is_running());
    service.shut_down();
    assert!(!service.engine.is_running());
}

#[test]
fn schedules() {
    let mut w = Window::new(|d| {
        example(d, "a", |j| {
            j.hooks.post = vec!["true".into()];
            let when = When::Day {
                at: vec!["02:30".parse().unwrap()],
                weekdays: Vec::new(),
            };
            j.automation.schedule = Some(artsync_config::Schedule::new(when));
        });
        example(d, "G/b", |j| j.automation.on_connect = OnConnect::Nothing);
    });
    w.until("there is no service", |a| {
        a.service() == ServiceState::Absent
    });
    assert!(w.sees("jobs do not start by themselves"));
    assert_eq!(w.app().data.next_runs.len(), 1);

    w.request(Request::Edit(w.job("a")));
    assert!(w.sees("the job does not start by itself"));
    w.type_into("At", ", 18:00");
    w.scroll_to("Execute the commands of this job without asking");
    w.click("Execute the commands of this job without asking");
    assert!(!w.sees("the job does not start by itself"));
    w.shot("editor-schedule");
    w.click("Save");
    let job = load_job(&w.job("a")).unwrap();
    assert!(job.automation.approves(&job.hooks));
    let schedule = job.automation.schedule.unwrap().to_string();
    assert_eq!(schedule, "every day at 02:30, 18:00");
    // Other commands need another approval.
    w.type_into("After every run", " # changed");
    assert!(w.sees("the job does not start by itself"));
    w.click("Save");
    let job = load_job(&w.job("a")).unwrap();
    assert_eq!(job.automation.approved_commands, None);
    w.request(Request::CloseTab);

    w.h.get_by_label("G").click_secondary();
    w.h.run_steps(3);
    w.click("Schedule…");
    w.h.get_by_label("Schedule").click();
    w.h.run_steps(3);
    w.click("every few hours");
    w.shot("group-schedule");
    w.click("Save");
    let tree = load_tree(&w.path("config/jobs"));
    let g = &tree.groups[&vec!["G".to_owned()]];
    assert!(g.run_sequential);
    assert_eq!(g.schedule.as_ref().unwrap().to_string(), "every 6 hours");
    w.until("both are shown", |a| a.data.next_runs.len() == 2);
    w.shot("jobs-schedule");
}

#[test]
fn a_job_runs_at_once() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        example(d, "b", |j| j.safety.max_delete_percent = 10);
        example(d, "c", |_| {});
    });
    w.h.get_by_label("a").click_secondary();
    w.h.run_steps(3);
    w.shot("menu");
    let runs = w.h.query_all_by_label("Run");
    // The toolbar has one, too.
    runs.last().unwrap().click();
    w.h.run_steps(3);
    w.until_phase(Phase::Done);
    assert!(w.path("backup/a/letter.txt").exists());
    assert!(w.sees("✔ success"));

    // Several: one that violates a rule does not stop the others, and can still be started.
    w.click("Jobs");
    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    w.h.run_steps(3);
    w.click("Run selected (3)");
    w.until("all have ended", |a| {
        a.tasks.len() == 3 && a.tasks.iter().all(|t| !t.is_active())
    });
    assert!(w.path("backup/c/letter.txt").exists());
    assert!(!w.path("backup/b/letter.txt").exists());
    w.request(Request::Show(w.job("b")));
    assert!(w.sees("Not started"));
    w.click("Run");
    w.type_into("Type 3 to confirm the deletions:", "3");
    w.click("Start");
    w.until("b is copied", |a| a.tasks.iter().all(|t| !t.is_active()));
    assert!(w.path("backup/b/letter.txt").exists());
    assert!(!w.path("backup/b/old.txt").exists());
}

#[test]
fn deleting_first_makes_space() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        for p in ["data/a/new.bin", "backup/a/surplus.bin"] {
            let f = fs::File::create(d.join(p)).unwrap();
            f.set_len(7 << 40).unwrap();
        }
    });
    w.click("a");
    w.click("Run");
    w.until_phase(Phase::Asking);
    assert!(w.sees("too little") && w.sees("if surplus files are deleted first"));
    w.shot("delete-first");
    w.click("Delete surplus files first");
    assert!(w.sees("✔ enough") && !w.sees("too little"));
    w.click("Delete surplus files first");
    assert!(w.sees("too little"));
    // Without copying anything.
    w.click("Only delete");
    assert!(w.sees("✔ enough") && w.sees("Delete 4") && w.sees("New 0"));
    w.click("Include everything");
    assert!(w.sees("too little") && w.sees("New 5"));
    w.click("Only delete");
    w.click("Run");
    w.until_phase(Phase::Done);
    assert!(!w.path("backup/a/surplus.bin").exists());
    assert!(!w.path("backup/a/new.bin").exists());
    assert!(!w.path("backup/a/letter.txt").exists());

    // The choice is what is executed.
    fs::remove_file(w.path("data/a/new.bin")).unwrap();
    fs::write(w.path("backup/a/surplus.txt"), "").unwrap();
    w.click("Compare again");
    w.until_phase(Phase::Done);
    w.click("Delete surplus files first");
    w.click("Run");
    assert!(w.sees("BEFORE copying"));
    w.click("Start");
    w.until("the run is finished", |a| {
        !a.tasks[0].dry_run && !a.tasks[0].is_active()
    });
    assert!(a_plan(&w).delete_first);
    assert!(w.path("backup/a/letter.txt").exists());
    assert!(!w.path("backup/a/surplus.txt").exists());
}

fn a_plan(w: &Window) -> Arc<artsync_core::Plan> {
    w.app().tasks[0].state().plan.clone().unwrap()
}

#[test]
fn closing_a_tab_ends_the_job() {
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        example(d, "b", |j| j.safety.max_delete_percent = 10);
    });
    let close = |w: &mut Window| {
        let task = Arc::clone(w.app().tasks.last().unwrap());
        w.request(Request::CloseTab);
        w.until("it has ended", |a| a.tasks.iter().all(|t| !t.is_active()));
        // Its memory is released.
        assert!(w.app().tabs.is_empty() && task.state().plan.is_none());
    };
    w.click("a");
    w.click("Compare");
    w.until_phase(Phase::Done);
    close(&mut w);
    assert!(!w.sees("compared"));
    w.click("b");
    w.click("Run");
    w.until_phase(Phase::Asking);
    close(&mut w);
    assert!(!w.path("backup/b/letter.txt").exists());
    // Compares again.
    w.request(Request::Show(w.job("a")));
    w.until_phase(Phase::Done);
    assert!(w.sees("letter.txt"));
}

#[test]
fn settings() {
    let mut w = Window::new(|d| example(d, "a", |_| {}));
    w.click("Settings");
    w.shot("settings");
    w.scroll_to("Keep their logs, too");
    w.shot("settings-end");
    w.click("Keep their logs, too");
    w.scroll_to("dark");
    w.click("Show the plan and ask before every run");
    w.click("dark");
    w.click("125 %");
    w.until("they are saved", |a| {
        artsync_config::load_settings(&a.paths.settings_file())
            .is_ok_and(|s| s.logs.keep_successful)
    });
    let look = w.app().ui_state.look.clone();
    assert_eq!((look.zoom, look.theme), (1.25, artsync_config::Theme::Dark));
    w.h.state_mut().ui_state.look.table_font = 20.0;
    w.h.state_mut().save_state();
    let state = artsync_config::load_ui_state(&w.app().paths.ui_state_file());
    assert_eq!(state.look.table_font, 20.0);
    assert!(state.confirm_run);
    // A folder that cannot be used is not saved.
    w.scroll_to("Folder");
    w.type_into("Folder", "logs");
    w.click("Successful runs");
    w.h.key_press(egui::Key::Escape);
    w.until("it is refused", |_| true);
    let saved = artsync_config::load_settings(&w.app().paths.settings_file()).unwrap();
    assert_eq!(saved.logs.dir, None);
    w.click("Jobs");
    w.shot("jobs-dark");
    w.click("a");
    w.click("Run");
    w.until_phase(Phase::Asking);
    w.shot("plan-dark");
}

/// A line in the history, as if the job had run that many days ago.
fn past_run(dir: &Path, id: &str, days: i64, status: &str) {
    let paths = paths(dir);
    let file = fs::canonicalize(paths.jobs_dir().join(format!("{id}.json"))).unwrap();
    let started = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days + 1);
    let line = format!(
        r#"{{"job_file":{file:?},"job_id":"{id}","job_name":"{id}","source":"/s","target":"/t","source_device":null,"target_device":null,"started":"{started}","duration_ms":5000,"status":"{status}","reason":null,"created_dirs":0,"copied":3,"overwritten":0,"deleted":0,"bytes":7,"errors":0,"warnings":0}}"#
    );
    fs::create_dir_all(&paths.state_dir).unwrap();
    let mut text = fs::read_to_string(paths.history_file()).unwrap_or_default();
    text += &(line + "\n");
    fs::write(paths.history_file(), text).unwrap();
}

#[test]
fn outdated_backups_are_marked() {
    let mut w = Window::new(|d| {
        for id in ["Daily/fresh", "Daily/old", "Daily/older", "Daily/failing"] {
            example(d, id, |_| {});
        }
        example(d, "Daily/off", |j| j.enabled = false);
        example(d, "Monthly/sub/photos", |_| {});
        example(d, "new", |_| {});
        past_run(d, "Daily/fresh", 2, "success");
        past_run(d, "Daily/old", 9, "warnings");
        past_run(d, "Daily/older", 23, "success");
        // Runs every day, but does not succeed.
        past_run(d, "Daily/failing", 11, "success");
        past_run(d, "Daily/failing", 0, "failed");
        past_run(d, "Daily/off", 50, "success");
        past_run(d, "Monthly/sub/photos", 20, "success");
    });
    w.shot("outdated");
    for text in [
        "⚠ 3 outdated",
        "⚠ 9 days ago",
        "⚠ 23 days ago",
        "⚠ success 11 days ago",
        "⚠ 20 days ago",
        "⚠ never",
    ] {
        assert!(w.sees(text), "{text}");
    }
    // Neither recent nor disabled ones.
    assert!(!w.sees("2 days ago") && !w.sees("50 days ago"));
    assert_eq!(w.h.query_all_by_label("⚠ 1 outdated").count(), 2);
    let days = |w: &Window, group: &str| {
        let tree = load_tree(&w.path("config/jobs"));
        assert!(tree.errors.is_empty());
        let group = tree.groups.get(&[group.to_owned()][..]);
        group.and_then(|g| g.outdated_days)
    };
    let dialog = |w: &mut Window, group: &str| {
        w.h.get_by_label(group).click_secondary();
        w.h.run_steps(3);
        w.click("Outdated backups…");
    };

    // Also applies to the group within it.
    dialog(&mut w, "Monthly");
    assert!(w.sees("as in the settings (after 7 days)"));
    w.shot("outdated-dialog");
    w.click("never");
    w.click("Save");
    assert_eq!(days(&w, "Monthly"), Some(0));
    w.until("it is shown", |a| {
        a.data.tree.groups.contains_key(&["Monthly".to_owned()][..])
    });
    assert!(!w.sees("20 days ago") && !w.sees("1 outdated"));
    assert!(w.sees("3 outdated"));

    // The groups that are closed show it, too.
    w.click("Daily");
    assert!(w.sees("3 outdated") && !w.sees("9 days ago"));
    w.click("Daily");

    // The setting for all others.
    let settings = artsync_config::Settings {
        outdated_days: 10,
        ..Default::default()
    };
    artsync_config::save_settings(&w.app().paths.settings_file(), &settings).unwrap();
    w.until("the setting is read", |a| {
        let env = a.data.env.as_ref();
        env.is_some_and(|e| e.settings.outdated_days == 10)
    });
    assert!(w.sees("2 outdated") && !w.sees("9 days ago"));

    dialog(&mut w, "Monthly");
    w.click("as in the settings (after 10 days)");
    w.click("Save");
    assert_eq!(days(&w, "Monthly"), None);
}

#[test]
fn changing_a_whole_group() {
    let mut w = Window::new(|d| {
        example(d, "G/a", |_| {});
        example(d, "G/sub/b", |j| j.enabled = false);
        example(d, "H/c", |_| {});
    });
    w.request(series(vec![w.job("G/a")], false));
    w.until("the run is in the history", |a| a.data.last_runs.len() == 1);
    let menu = |w: &mut Window, group: &str, item: &str| {
        w.h.get_by_label(group).click_secondary();
        w.h.run_steps(3);
        w.shot("group-menu-all");
        w.click(item);
    };
    let enabled =
        |w: &Window| ["G/a", "G/sub/b", "H/c"].map(|j| load_job(&w.job(j)).unwrap().enabled);
    menu(&mut w, "G", "Disable all jobs");
    assert_eq!(enabled(&w), [false, false, true]);
    w.until("it is shown", |a| !a.data.tree.jobs[0].job.enabled);
    menu(&mut w, "G", "Enable all jobs");
    assert_eq!(enabled(&w), [true, true, true]);

    menu(&mut w, "G", "Colors…");
    w.click("Background: blue");
    w.click("Text: orange");
    w.shot("group-colors");
    w.click("Save");
    let g = |n: &str| vec![n.to_owned()];
    w.until("the colors are read", |a| {
        a.data
            .tree
            .colors(&["G".to_owned(), "sub".to_owned()])
            .text
            .is_some()
    });
    w.click("G-a");
    w.h.get_by_label("G-a").click_secondary();
    w.h.run_steps(3);
    w.shot("job-menu");
    w.click("Symbol…");
    w.click("📷");
    w.shot("job-symbol");
    w.click("Save");
    let icon = load_job(&w.job("G/a")).unwrap().icon.unwrap();
    assert_eq!(icon.symbol, "📷");
    w.until("the symbol is read", |a| {
        a.data.tree.jobs[0].job.icon.is_some()
    });
    w.shot("jobs-colors");

    w.app_mut().ui_state.closed_groups.insert("G/sub".into());
    menu(&mut w, "G", "Rename…");
    w.type_into("Group name", "X");
    w.click("Rename");
    // The text cursor may be at the start or the end.
    let tree = load_tree(&w.path("config/jobs"));
    let name = tree.folders.first().unwrap()[0].clone();
    assert!(name == "GX" || name == "XG", "{name}");
    assert!(tree.errors.is_empty() && tree.groups.contains_key(&g(&name)));
    w.until("it is shown", |a| {
        a.data.tree.folders.contains(&vec![name.clone()])
    });
    let file = w.job(&format!("{name}/a"));
    let run = w.app().data.last_run(&file).expect("the last run is kept");
    assert_eq!(run.job_id, format!("{name}/a"));
    assert!(
        w.app()
            .ui_state
            .closed_groups
            .contains(&format!("{name}/sub"))
    );

    menu(&mut w, "H", "Collapse all groups");
    assert!(!w.sees("H-c"));
    menu(&mut w, "H", "Expand all groups");
    assert!(w.sees("H-c"));
}

#[test]
fn the_columns_fill_the_window() {
    // Far wider than the window, as it happened with a large font.
    let mut w = Window::new(|d| {
        example(d, "a", |_| {});
        fs::create_dir_all(d.join("config")).unwrap();
        let state = r#"{"columns": {"jobs": [295, 278, 364, 185, 90, 125, 450]}}"#;
        fs::write(d.join("config/ui-state.json"), state).unwrap();
    });
    let left = |w: &Window, name: &str| w.h.get_by_label(name).rect().left();
    for width in [900.0, 1280.0, 2200.0] {
        w.h.set_size(egui::vec2(width, 760.0));
        w.h.run_steps(4);
        // The last column has a share of 450 / 1787.
        let share = (width - left(&w, "Status")) / width;
        assert!((0.23..0.28).contains(&share), "{width}: {share}");
        w.shot(&format!("jobs-{width}"));
    }
    // Dragging a line: the columns before it stay, the others make way.
    let (source, target) = (left(&w, "Source"), left(&w, "Target"));
    let from = egui::pos2(target - 5.0, w.h.get_by_label("Target").rect().center().y);
    w.h.drag_at(from);
    w.h.run_steps(2);
    let to = from + egui::vec2(120.0, 0.0);
    w.h.hover_at(to);
    w.h.run_steps(2);
    w.h.drop_at(to);
    w.h.run_steps(4);
    assert_eq!(left(&w, "Source"), source);
    let moved = left(&w, "Target") - target;
    assert!((110.0..130.0).contains(&moved), "{moved}");
    assert!(left(&w, "Status") < 2100.0);
}

#[test]
fn themes() {
    let mut w = Window::new(|d| {
        example(d, "G/a", |_| {});
        example(d, "b", |_| {});
    });
    w.request(Request::Settings);
    for (mode, palette) in [
        ("light", "Standard"),
        ("light", "Slate"),
        ("dark", "Nord"),
        ("light", "Solarized"),
        ("dark", "Forest"),
    ] {
        w.click(mode);
        w.click(palette);
        w.shot(&format!("settings-{palette}"));
        w.click("Jobs");
        w.click("b");
        w.shot(&format!("jobs-{palette}"));
        w.request(Request::Settings);
    }
    let look = &w.app().ui_state.look;
    assert_eq!(look.palette, artsync_config::Palette::Forest);
}

/// The window can be small, and 200 % halve what fits into it.
#[test]
fn every_page_fits_into_the_window() {
    use eframe::egui::accesskit::Role;
    let mut w = Window::new(|d| {
        example(d, "Group/a", |j| {
            j.hooks.post = vec!["true".into()];
            j.automation.schedule = Some(artsync_config::Schedule::new(When::Day {
                at: vec!["02:30".parse().unwrap()],
                weekdays: Vec::new(),
            }));
        });
        example(d, "b", |j| j.safety.max_delete_percent = 10);
    });
    w.request(Request::Compare {
        file: w.job("b"),
        delete_first: false,
    });
    w.until_phase(Phase::Done);
    w.request(Request::Edit(w.job("Group/a")));
    w.request(Request::New(Vec::new()));
    for (width, height) in [
        (1280.0, 760.0),
        (900.0, 700.0),
        (640.0, 400.0),
        (320.0, 200.0),
    ] {
        w.h.set_size(egui::vec2(width, height));
        for page in [
            "Jobs",
            "History",
            "Import",
            "Settings",
            "b",
            "Edit Group-a",
            "New job",
        ] {
            w.h.run_steps(2);
            w.h.get_by_role_and_label(Role::Tab, page).click();
            w.h.run_steps(4);
            w.shot(&format!("fits-{width}-{page}"));
            let mut n = 0;
            for role in [
                Role::Button,
                Role::CheckBox,
                Role::TextInput,
                Role::ComboBox,
            ] {
                for node in w.h.query_all_by_role(role) {
                    let (rect, name) = (node.rect(), node.accesskit_node().label());
                    // The tabs of the jobs scroll sideways in a low window.
                    let is_tab = name.as_ref().is_some_and(|n| n.starts_with("Close "));
                    let fits = is_tab || rect.left() >= 0.0 && rect.right() <= width;
                    assert!(fits, "{width}, {page}: {name:?} at {rect:?}");
                    n += 1;
                }
            }
            assert!(n > 0 || page == "Jobs");
        }
    }
}

#[test]
fn settings_are_saved_when_the_page_is_left() {
    let mut w = Window::new(|d| example(d, "a", |_| {}));
    let dir = w.path("logs");
    w.click("Settings");
    w.type_into("Folder", dir.to_str().unwrap());
    w.click("Jobs");
    assert!(w.app().tabs.is_empty());
    let saved = artsync_config::load_settings(&w.app().paths.settings_file()).unwrap();
    assert_eq!(saved.logs.dir, Some(dir));
}

#[test]
fn every_symbol_is_in_the_fonts() {
    let w = Window::new(|_| {});
    let font = egui::FontId::proportional(14.0);
    let buttons = crate::widgets::icon::ALL.map(|i| i.0);
    let all = buttons.iter().chain(&crate::appearance::SYMBOLS);
    let missing: Vec<_> = all
        .filter(|i| !w.h.ctx.fonts_mut(|f| f.has_glyphs(&font, i)))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn hint_about_the_graphics_driver_can_be_closed() {
    let mut w = Window::new(|_| ());
    assert!(!w.sees("Grafiktreiber"));
    w.app_mut().shows_gpu_hint = true;
    w.h.run_steps(2);
    assert!(w.sees("Bitte den Rechner neu starten"));
    w.click("Schließen");
    assert!(!w.sees("Grafiktreiber"));
}
