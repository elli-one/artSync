//! The symbol in the panel.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use artsync_config::load_tree;
use artsync_core::names::visible;
use artsync_core::task::Phase;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem, SubMenu};
use ksni::{Category, Status, ToolTip};

use crate::desktop::{open_gui, run_now};
use crate::server::Service;

/// More jobs would not fit on the screen.
const MAX_JOBS: usize = 30;

struct Tray {
    service: Arc<Service>,
    shown: Shown,
    /// The panel no longer shows symbols.
    offline: Arc<AtomicBool>,
}

#[derive(Clone, Default, PartialEq)]
struct Shown {
    /// Text and ID of the task.
    active: Vec<(String, u64)>,
    asks: bool,
    /// Name and file.
    jobs: Vec<(String, PathBuf)>,
}

impl Shown {
    fn new(service: &Service) -> Self {
        let mut s = Self::default();
        for t in service.engine.tasks() {
            if t.dry_run || !t.is_active() {
                continue;
            }
            let phase = t.phase();
            let doing = match phase {
                _ if t.is_stopping() => "stopping".into(),
                Phase::Queued | Phase::Done => "waiting".into(),
                Phase::Commands => "commands".into(),
                Phase::Scanning => "comparing".into(),
                Phase::Asking => "waits for you".into(),
                Phase::Running => t.progress().map_or("running".into(), |p| {
                    if p.is_finishing {
                        "finishing".into()
                    } else {
                        format!("{} %", p.percent())
                    }
                }),
            };
            s.asks |= phase == Phase::Asking;
            s.active
                .push((format!("{}: {doing}", visible(&t.job.job.name)), t.id));
        }
        let tree = load_tree(&service.paths.jobs_dir());
        let enabled = tree.jobs.iter().filter(|e| e.job.enabled);
        s.jobs = enabled
            .map(|e| (visible(&e.id()), e.path.clone()))
            .collect();
        s
    }
}

/// An underscore marks the next letter as a shortcut.
fn label(s: &str) -> String {
    s.replace('_', "__")
}

impl Tray {
    fn item(text: &str, activate: impl Fn(&mut Self) + Send + 'static) -> MenuItem<Self> {
        StandardItem {
            label: label(text),
            activate: Box::new(activate),
            ..StandardItem::default()
        }
        .into()
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "artsync".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn title(&self) -> String {
        "artsync".into()
    }

    fn icon_name(&self) -> String {
        if self.shown.active.is_empty() {
            "drive-harddisk".into()
        } else {
            "emblem-synchronizing".into()
        }
    }

    fn status(&self) -> Status {
        if self.shown.asks {
            Status::NeedsAttention
        } else {
            Status::Active
        }
    }

    fn attention_icon_name(&self) -> String {
        "dialog-question".into()
    }

    fn tool_tip(&self) -> ToolTip {
        let lines: Vec<_> = self.shown.active.iter().map(|(t, _)| t.as_str()).collect();
        ToolTip {
            title: "artsync".into(),
            description: if lines.is_empty() {
                "no job in progress".into()
            } else {
                lines.join("\n")
            },
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open_gui();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut m = vec![Self::item("Open artsync", |_| open_gui())];
        m.push(MenuItem::Separator);
        for (text, id) in &self.shown.active {
            let id = *id;
            let stop = Self::item("Stop", move |t| {
                if let Some(t) = t.service.engine.task(id) {
                    t.stop();
                }
            });
            m.push(
                SubMenu {
                    label: label(text),
                    submenu: vec![stop],
                    ..SubMenu::default()
                }
                .into(),
            );
        }
        let jobs = self.shown.jobs.iter().take(MAX_JOBS);
        let jobs: Vec<_> = jobs
            .map(|(name, file)| {
                let file = file.clone();
                Self::item(name, move |t| {
                    if let Err(e) = run_now(&t.service, std::slice::from_ref(&file)) {
                        eprintln!("{e}");
                    }
                })
            })
            .collect();
        m.push(
            SubMenu {
                label: "Run now".into(),
                enabled: !jobs.is_empty(),
                submenu: jobs,
                ..SubMenu::default()
            }
            .into(),
        );
        m
    }

    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        self.offline.store(true, Ordering::Relaxed);
        // Ends; `run` tries again later.
        false
    }
}

/// Shows the symbol until the service is stopped. Without a panel for it, everything else
/// works nevertheless.
pub fn run(service: &Arc<Service>) {
    const RETRY: Duration = Duration::from_secs(20);
    const UPDATE: Duration = Duration::from_secs(1);
    let offline = Arc::new(AtomicBool::new(false));
    let mut handle: Option<Handle<Tray>> = None;
    let mut shown = Shown::default();
    let mut tried: Option<Instant> = None;
    while !service.is_quitting() {
        if offline.swap(false, Ordering::Relaxed) {
            handle = None;
        }
        let new = if handle.is_some() || tried.is_none_or(|t| t.elapsed() > RETRY) {
            Shown::new(service)
        } else {
            std::thread::sleep(UPDATE);
            continue;
        };
        match &handle {
            None => {
                tried = Some(Instant::now());
                let tray = Tray {
                    service: Arc::clone(service),
                    shown: new.clone(),
                    offline: Arc::clone(&offline),
                };
                // Fails for example if the panel is not there yet.
                handle = tray.spawn().ok();
            }
            Some(h) if new != shown => {
                let s = new.clone();
                if h.update(move |t| t.shown = s).is_none() {
                    handle = None;
                }
            }
            Some(_) => {}
        }
        shown = new;
        std::thread::sleep(UPDATE);
    }
    if let Some(h) = handle {
        h.shutdown().wait();
    }
}
