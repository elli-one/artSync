//! The connection of the GUI to the service. The tasks of the service are mirrored here.

use std::collections::BTreeSet;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use artsync_config::Paths;
use artsync_core::Plan;
use artsync_core::engine::{Start, Started};
use artsync_core::task::{Command, Notify, Snapshot, Task};

use crate::protocol::{Connection, Request, Response};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    /// Not known yet.
    Connecting,
    Absent,
    Connected,
    /// It is running, but cannot be used.
    Unusable(String),
}

pub struct Client {
    shared: Arc<Shared>,
}

struct Shared {
    paths: Paths,
    notify: Notify,
    state: Mutex<ServiceState>,
    tasks: Mutex<Vec<Arc<Task>>>,
    /// For everything that does not wait; the other connection belongs to the thread.
    requests: Mutex<Option<Connection>>,
    commands: Mutex<Sender<(u64, Command)>>,
    closed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
    }
}

impl Client {
    /// Connects as soon as there is a service, and again if the connection is lost.
    pub fn start(paths: Paths, notify: Notify) -> Self {
        let (commands, received) = channel();
        let shared = Arc::new(Shared {
            paths,
            notify,
            state: Mutex::new(ServiceState::Connecting),
            tasks: Mutex::default(),
            requests: Mutex::default(),
            commands: Mutex::new(commands),
            closed: AtomicBool::new(false),
        });
        let s = Arc::downgrade(&shared);
        std::thread::spawn(move || {
            for (task, command) in received {
                let Some(s) = s.upgrade() else { return };
                // If this fails, the other thread notices that the connection is lost.
                let _ = s.request(&Request::Command { task, command });
            }
        });
        let s = Arc::clone(&shared);
        std::thread::spawn(move || {
            while !s.closed.load(Ordering::Relaxed) {
                let state = match s.session() {
                    Ok(why) => ServiceState::Unusable(why),
                    Err(_) => ServiceState::Absent,
                };
                *lock(&s.requests) = None;
                s.set_state(state);
                for t in lock(&s.tasks).iter().filter(|t| t.is_active()) {
                    t.lost();
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        Self { shared }
    }

    pub fn state(&self) -> ServiceState {
        lock(&self.shared.state).clone()
    }

    pub fn is_connected(&self) -> bool {
        self.state() == ServiceState::Connected
    }

    /// Mirrors of the tasks of the service.
    pub fn tasks(&self) -> Vec<Arc<Task>> {
        lock(&self.shared.tasks).clone()
    }

    /// Must not be repeated or done otherwise after an error: the service may have started
    /// the jobs nevertheless.
    pub fn start_jobs(&self, start: Start) -> Result<Started, String> {
        let s = &self.shared;
        match s.request(&Request::Start(start)) {
            Ok(Response::Started { tasks, errors }) => Ok(Started {
                tasks: tasks.iter().map(|t| s.mirror(t)).collect(),
                errors,
            }),
            Ok(Response::Error(e)) => Err(e),
            Ok(_) => Err("the service gives an unexpected answer".into()),
            Err(e) => Err(format!("the connection to the service was lost: {e}")),
        }
    }
}

impl Shared {
    fn set_state(&self, new: ServiceState) {
        let mut s = lock(&self.state);
        if *s != new {
            *s = new;
            drop(s);
            (self.notify)();
        }
    }

    fn request(&self, r: &Request) -> io::Result<Response> {
        let mut c = lock(&self.requests);
        let connection = c.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        let result = connection.request(r);
        if result.is_err() {
            // The next answer could belong to this request.
            *c = None;
        }
        result
    }

    /// The task that shows this one; its state may still be missing.
    fn mirror(&self, s: &Snapshot) -> Arc<Task> {
        let mut tasks = lock(&self.tasks);
        if let Some(t) = tasks.iter().find(|t| t.id == s.id) {
            return Arc::clone(t);
        }
        let commands = lock(&self.commands).clone();
        let id = s.id;
        let send = Box::new(move |c| {
            let _ = commands.send((id, c));
        });
        let t = Arc::new(Task::mirror(s, Arc::clone(&self.notify), send));
        tasks.push(Arc::clone(&t));
        t
    }

    /// Keeps the tasks up to date until the connection is lost. `Ok` contains the reason why
    /// the service cannot be used.
    fn session(&self) -> io::Result<String> {
        let mut c = Connection::connect(&self.paths)?;
        if let Err(why) = c.hello(&self.paths, true)? {
            return Ok(why);
        }
        let mut second = Connection::connect(&self.paths)?;
        if let Err(why) = second.hello(&self.paths, false)? {
            return Ok(why);
        }
        // Those of the previous connection were given up.
        lock(&self.tasks).clear();
        *lock(&self.requests) = Some(second);
        self.set_state(ServiceState::Connected);
        let mut current = 0;
        let mut missing = BTreeSet::new();
        while !self.closed.load(Ordering::Relaxed) {
            if lock(&self.requests).is_none() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            let known = lock(&self.tasks)
                .iter()
                .map(|t| (t.id, t.known()))
                .collect();
            let r = c.request(&Request::Sync {
                revision: current,
                known,
            })?;
            let Response::Sync { revision, tasks } = r else {
                return Ok("the service gives an unexpected answer".into());
            };
            current = revision;
            let ids: BTreeSet<u64> = tasks.iter().map(|t| t.id).collect();
            for s in tasks {
                self.update(&mut c, s)?;
            }
            // A task that was just started may be missing in an answer that is older.
            let mut own = lock(&self.tasks);
            own.retain(|t| ids.contains(&t.id) || !missing.contains(&t.id));
            missing = own.iter().map(|t| t.id).collect();
            missing.retain(|id| !ids.contains(id));
            drop(own);
            (self.notify)();
        }
        Err(io::ErrorKind::Interrupted.into())
    }

    fn update(&self, c: &mut Connection, s: Snapshot) -> io::Result<()> {
        let t = self.mirror(&s);
        let has = t.state().plan_version;
        let mut new = None;
        if s.plan_version != has && !t.is_discarded() {
            match c.request(&Request::Plan(s.id))? {
                Response::Plan { version, plan } if version == s.plan_version => {
                    new = Some(Arc::new(Plan::receive(&plan)?));
                }
                // It was released in the meantime.
                Response::Error(_) => {}
                // There is already another one, which the next answer belongs to.
                _ => return Ok(()),
            }
        }
        t.apply(s, new);
        Ok(())
    }
}
