//! Notifications, and starting the GUI.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use artsync_config::load_tree;
use artsync_core::engine::Start;
use artsync_core::task::Origin;
use notify_rust::{Hint, Notification, Timeout, Urgency};

use crate::scheduler::{Notice, Notifier, unattended};
use crate::server::Service;

/// Shows messages on the desktop.
pub fn notifier(service: &Arc<Service>) -> Notifier {
    let service = Arc::clone(service);
    Box::new(move |n| {
        let service = Arc::clone(&service);
        // Waits until the message is closed.
        std::thread::spawn(move || {
            if let Err(e) = show(&service, &n) {
                eprintln!("showing a notification: {e}");
            }
        });
    })
}

fn show(service: &Arc<Service>, n: &Notice) -> Result<(), notify_rust::error::Error> {
    let mut m = Notification::new();
    m.appname("artsync")
        .summary(&n.title)
        .body(&escape(&n.text))
        .icon(if n.is_problem {
            "dialog-warning"
        } else {
            "drive-harddisk"
        })
        .hint(Hint::DesktopEntry("io.github.elli_one.artsync".into()));
    if n.is_problem {
        m.urgency(Urgency::Normal);
    }
    if !n.run.is_empty() {
        m.action("run", "Run").timeout(Timeout::Never);
    }
    m.action("default", "Open artsync").action("open", "Open");
    m.show()?.wait_for_action(|a| match a {
        "run" => {
            if let Err(e) = run_now(service, &n.run) {
                eprintln!("{e}");
                let again = Notice {
                    title: "Not started".into(),
                    text: e,
                    is_problem: true,
                    run: Vec::new(),
                };
                notifier(service)(again);
            }
        }
        "default" | "open" => open_gui(),
        _ => {}
    });
    Ok(())
}

/// Some markup is allowed in messages.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Runs jobs without asking, with the settings and approvals that they have now.
pub fn run_now(service: &Service, files: &[PathBuf]) -> Result<(), String> {
    let tree = load_tree(&service.paths.jobs_dir());
    let jobs: Vec<_> = tree
        .jobs
        .iter()
        .filter(|e| files.contains(&e.path))
        .collect();
    if jobs.is_empty() {
        return Err("the job no longer exists or its file is broken".into());
    }
    let started = service.start(Start::Series(unattended(&jobs, false, Origin::User)))?;
    if started.errors.is_empty() {
        Ok(())
    } else {
        Err(started.errors.join("\n"))
    }
}

/// The program that was installed together with this one.
fn sibling(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name(name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}

pub fn open_gui() {
    std::thread::spawn(|| {
        let gui = sibling("artsync-gui");
        // The service may be older than the session and not know its display. A unit of its
        // own also survives the end of the service.
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--collect", "--quiet", "--"]).arg(&gui);
        if !succeeds(&mut c) && !succeeds(&mut Command::new(&gui)) {
            eprintln!("{} cannot be started", Path::new(&gui).display());
        }
    });
}

fn succeeds(c: &mut Command) -> bool {
    c.stdin(Stdio::null()).status().is_ok_and(|s| s.success())
}
