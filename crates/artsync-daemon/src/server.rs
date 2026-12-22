//! Accepts the connections of the clients.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use artsync_config::Paths;
use artsync_core::engine::{Engine, Start, Started};
use artsync_core::task::{Known, Phase, Task};
use rustix::fs::FlockOperation;

use crate::protocol::{Connection, Hello, Request, Response, SYNC_TIMEOUT, is_same_user};

/// Counts the changes that clients may want to show.
#[derive(Default)]
pub struct Changes {
    revision: Mutex<u64>,
    changed: Condvar,
}

impl Changes {
    pub fn add(&self) {
        *self.revision.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.changed.notify_all();
    }

    /// Returns the current revision as soon as it is not `known`, or after `timeout`.
    pub fn wait(&self, known: u64, timeout: Duration) -> u64 {
        let r = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
        let r = self
            .changed
            .wait_timeout_while(r, timeout, |r| *r == known)
            .unwrap_or_else(PoisonError::into_inner);
        *r.0
    }
}

/// What all parts of the service share.
pub struct Service {
    pub paths: Paths,
    pub engine: Engine,
    pub changes: Arc<Changes>,
    /// Clients that show tasks and answer questions.
    pub clients: AtomicUsize,
    pub quit: AtomicBool,
    /// Held until the end: only one service may work with these settings.
    _lock: File,
}

impl Service {
    /// `None` if the service is already running.
    pub fn new(paths: Paths) -> io::Result<Option<Arc<Self>>> {
        fs::create_dir_all(&paths.state_dir)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.service_lock())?;
        match rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let changes = Arc::<Changes>::default();
        let c = Arc::clone(&changes);
        Ok(Some(Arc::new(Self {
            engine: Engine::new(paths.clone(), Arc::new(move || c.add())),
            paths,
            changes,
            clients: AtomicUsize::new(0),
            quit: AtomicBool::new(false),
            _lock: lock,
        })))
    }

    pub fn is_quitting(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }

    pub fn start(&self, what: Start) -> Result<Started, String> {
        if self.is_quitting() {
            return Err("the service is being stopped".into());
        }
        self.engine.start(what)
    }

    /// Is a window open that shows what happens?
    pub fn has_clients(&self) -> bool {
        self.clients.load(Ordering::Relaxed) > 0
    }

    /// Waits for clients in the background.
    pub fn listen(self: &Arc<Self>) -> io::Result<()> {
        let path = self.paths.socket();
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        // Left by a service that was killed; the lock shows that there is no other one.
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let service = Arc::clone(self);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    // E.g. too many open files.
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                };
                let service = Arc::clone(&service);
                std::thread::spawn(move || {
                    // Usually because the client was closed.
                    let _ = service.serve(stream);
                });
            }
        });
        Ok(())
    }

    /// Ends all runs properly and waits for that.
    pub fn shut_down(&self) {
        self.quit.store(true, Ordering::Relaxed);
        let _ = fs::remove_file(self.paths.socket());
        while self.engine.is_running() {
            self.engine.stop();
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn serve(&self, stream: UnixStream) -> io::Result<()> {
        is_same_user(&stream)?;
        let mut c = Connection::new(stream)?;
        let Some(Request::Hello { interactive }) = c.receive()? else {
            return Ok(());
        };
        c.send(&Response::Hello(Hello::new(&self.paths)))?;
        let _client = interactive.then(|| Client::new(self));
        while let Some(r) = c.receive()? {
            c.send(&self.answer(r))?;
        }
        Ok(())
    }

    fn answer(&self, r: Request) -> Response {
        let new = |t: &Arc<Task>| t.snapshot(Known::default());
        match r {
            Request::Hello { .. } => Response::Hello(Hello::new(&self.paths)),
            Request::Sync { revision, known } => {
                let revision = self.wait(revision);
                let tasks = self.engine.tasks();
                let snapshot =
                    |t: &Arc<Task>| t.snapshot(known.get(&t.id).copied().unwrap_or_default());
                Response::Sync {
                    revision,
                    tasks: tasks.iter().map(snapshot).collect(),
                }
            }
            Request::Plan(id) => {
                let plan = self.engine.task(id).and_then(|t| {
                    let s = t.state();
                    Some((s.plan_version, s.plan.clone()?))
                });
                let json = plan.map(|(version, p)| (version, p.send()));
                match json {
                    Some((version, Ok(plan))) => Response::Plan { version, plan },
                    Some((_, Err(e))) => Response::Error(e.to_string()),
                    None => Response::Error("there is no plan".into()),
                }
            }
            Request::Start(s) => match self.start(s) {
                Ok(s) => Response::Started {
                    tasks: s.tasks.iter().map(new).collect(),
                    errors: s.errors,
                },
                Err(e) => Response::Error(e),
            },
            Request::Command { task, command } => match self.engine.task(task) {
                Some(t) => {
                    t.command(command);
                    self.changes.add();
                    Response::Ok
                }
                None => Response::Error("the task no longer exists".into()),
            },
        }
    }

    /// Waits for something new, but not too often and, while there is progress, not long.
    fn wait(&self, revision: u64) -> u64 {
        const PROGRESS: Duration = Duration::from_millis(250);
        let in_progress = self
            .engine
            .tasks()
            .iter()
            .any(|t| matches!(t.phase(), Phase::Scanning | Phase::Running));
        let started = Instant::now();
        let timeout = if in_progress { PROGRESS } else { SYNC_TIMEOUT };
        let new = self.changes.wait(revision, timeout);
        // Several changes at once, e.g. many messages.
        const PAUSE: Duration = Duration::from_millis(30);
        std::thread::sleep(PAUSE.saturating_sub(started.elapsed()));
        new
    }
}

struct Client<'a>(&'a Service);

impl<'a> Client<'a> {
    fn new(s: &'a Service) -> Self {
        s.clients.fetch_add(1, Ordering::Relaxed);
        Self(s)
    }
}

impl Drop for Client<'_> {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::Relaxed);
    }
}
