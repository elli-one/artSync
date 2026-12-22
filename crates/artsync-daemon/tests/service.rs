//! The service and a client in one process, connected by the socket.
#![cfg(feature = "service")]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use artsync_config::{Job, Paths, job_file, save_job};
use artsync_core::engine::Start;
use artsync_core::task::{Answer, Choice, Done, Phase, Question, Task};
use artsync_daemon::client::{Client, ServiceState};
use artsync_daemon::server::Service;

struct Fixture {
    dir: tempfile::TempDir,
    paths: Paths,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: Some(dir.path().into()),
            config_dir: dir.path().join("config"),
            state_dir: dir.path().join("state"),
            data_dir: dir.path().join("data"),
            runtime_dir: Some(dir.path().join("run")),
        };
        Self { dir, paths }
    }

    fn service(&self) -> Arc<Service> {
        let s = Service::new(self.paths.clone()).unwrap().unwrap();
        s.listen().unwrap();
        s
    }

    fn client(&self) -> Client {
        Client::start(self.paths.clone(), Arc::new(|| {}))
    }

    fn job(&self, name: &str, change: impl FnOnce(&mut Job)) -> PathBuf {
        let dir = self.dir.path().join(name);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("dst")).unwrap();
        for i in 0..20 {
            fs::write(dir.join(format!("src/{i}")), "a").unwrap();
        }
        let mut job = Job::new(name, dir.join("src"), dir.join("dst"));
        change(&mut job);
        let file = job_file(&self.paths.jobs_dir(), &[], name);
        save_job(&file, &job).unwrap();
        file
    }

    fn copied(&self, name: &str) -> usize {
        let dir = self.dir.path().join(name).join("dst");
        fs::read_dir(dir).unwrap().count()
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run(file: PathBuf) -> Start {
    Start::Run {
        file,
        delete_first: false,
        compared: None,
    }
}

fn started(c: &Client, s: Start) -> Arc<Task> {
    let mut s = c.start_jobs(s).unwrap();
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    s.tasks.remove(0)
}

#[test]
fn a_run_with_questions() {
    let f = Fixture::new();
    let file = f.job("a", |j| j.hooks.pre = vec!["echo hello".into()]);
    let client = f.client();
    until("absent", || client.state() == ServiceState::Absent);
    assert!(client.start_jobs(run(file.clone())).is_err());
    let service = f.service();
    assert!(Service::new(f.paths.clone()).unwrap().is_none());
    until("connected", || client.is_connected());
    assert!(service.has_clients());

    let t = started(&client, run(file.clone()));
    assert!(t.is_mirror());
    until("commands", || {
        matches!(t.state().question, Some(Question::Hooks(_)))
    });
    assert!(client.start_jobs(run(file.clone())).is_err());
    t.answer(Answer::Hooks(true));
    until("plan", || {
        matches!(t.state().question, Some(Question::Plan))
    });
    let plan = t.state().plan.clone().unwrap();
    assert_eq!(plan.summary.copy_new.count, 20);
    // The second window sees the same.
    let second = f.client();
    until("second client", || second.tasks().len() == 1);
    let u = second.tasks().remove(0);
    until("second plan", || u.state().question.is_some());
    let left_out = (0..plan.items.len()).map(|i| i == 0).collect();
    u.answer(Answer::Plan(Choice {
        left_out,
        ..Choice::default()
    }));
    until("done", || !t.is_active() && !u.is_active());
    assert_eq!(f.copied("a"), 19);
    let s = t.state();
    assert!(
        matches!(&s.done, Some(Done::Finished { report, .. }) if report.done.copy_new.count == 19)
    );
    let hello = |m: &&artsync_core::task::Message| m.text.contains("| hello");
    assert_eq!(s.messages.iter().filter(hello).count(), 1);
    drop(s);
    drop((client, second));
    until("clients are gone", || !service.has_clients());
}

#[test]
fn a_comparison_is_executed_later() {
    let f = Fixture::new();
    let file = f.job("a", |_| {});
    let _service = f.service();
    let client = f.client();
    until("connected", || client.is_connected());
    let compare = Start::Compare {
        file: file.clone(),
        delete_first: false,
    };
    let c = started(&client, compare);
    until("compared", || c.phase() == Phase::Done);
    assert!(c.state().plan.is_some());
    let t = started(
        &client,
        Start::Run {
            file,
            delete_first: false,
            compared: Some((c.id, Choice::default())),
        },
    );
    until("done", || !t.is_active());
    assert_eq!(f.copied("a"), 20);
    until("replaced", || client.tasks().len() == 1);
}

#[test]
fn stopping_the_service() {
    let f = Fixture::new();
    let file = f.job("a", |j| j.hooks.pre = vec!["sleep 60".into()]);
    let service = f.service();
    let client = f.client();
    until("connected", || client.is_connected());
    let t = started(&client, run(file.clone()));
    until("commands", || t.phase() == Phase::Asking);
    t.answer(Answer::Hooks(true));
    until("sleeps", || t.phase() == Phase::Commands);
    let start = Instant::now();
    service.shut_down();
    assert!(start.elapsed() < Duration::from_secs(20));
    assert!(service.start(run(file)).is_err());
    assert!(!f.paths.socket().exists());
    until("the client knows", || !t.is_active());
    assert_eq!(f.copied("a"), 0);
}

#[test]
fn other_settings_are_refused() {
    let f = Fixture::new();
    let _service = f.service();
    let mut paths = f.paths.clone();
    paths.config_dir = f.dir.path().join("other");
    let client = Client::start(paths, Arc::new(|| {}));
    until("refused", || {
        matches!(client.state(), ServiceState::Unusable(_))
    });
}
