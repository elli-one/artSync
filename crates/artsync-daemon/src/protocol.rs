//! What the service and its clients tell each other: one JSON value per line, and one
//! answer to every request.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use artsync_config::Paths;
use artsync_core::engine::Start;
use artsync_core::task::{Command, Known, Snapshot};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Changes whenever one side would not understand the other one any more.
pub const PROTOCOL: u32 = 1;

/// The service answers [`Request::Sync`] at the latest after this time.
pub const SYNC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Always the first one.
    Hello {
        /// The client shows tasks and can answer questions.
        interactive: bool,
    },
    /// Waits until something is different from `revision`.
    Sync {
        revision: u64,
        known: BTreeMap<u64, Known>,
    },
    /// The plan of a task.
    Plan(u64),
    Start(Start),
    Command {
        task: u64,
        command: Command,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Hello(Hello),
    Sync {
        revision: u64,
        /// All tasks, the oldest first.
        tasks: Vec<Snapshot>,
    },
    Plan {
        version: u64,
        /// For [`artsync_core::Plan::receive`].
        plan: String,
    },
    Started {
        tasks: Vec<Snapshot>,
        errors: Vec<String>,
    },
    Ok,
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    pub pid: u32,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Hello {
    pub fn new(paths: &Paths) -> Self {
        Self {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            pid: std::process::id(),
            config_dir: paths.config_dir.clone(),
            state_dir: paths.state_dir.clone(),
        }
    }

    /// Why this service cannot be used with these paths.
    pub fn problem(&self, paths: &Paths) -> Option<String> {
        if self.protocol != PROTOCOL {
            return Some(format!(
                "the service is another version ({}); restart it",
                self.version
            ));
        }
        let same = self.config_dir == paths.config_dir && self.state_dir == paths.state_dir;
        (!same).then(|| {
            format!(
                "the service uses other settings: {}",
                self.config_dir.display()
            )
        })
    }
}

pub struct Connection {
    reader: BufReader<UnixStream>,
}

impl Connection {
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        // Somebody who does not read must not block anything.
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self {
            reader: BufReader::new(stream),
        })
    }

    pub fn connect(paths: &Paths) -> io::Result<Self> {
        let stream = UnixStream::connect(paths.socket())?;
        is_same_user(&stream)?;
        stream.set_read_timeout(Some(SYNC_TIMEOUT * 4))?;
        Self::new(stream)
    }

    pub fn send(&mut self, value: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_string(value)?;
        line.push('\n');
        self.reader.get_mut().write_all(line.as_bytes())
    }

    /// `None` if the other side has closed the connection.
    pub fn receive<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&line)?))
    }

    pub fn request(&mut self, r: &Request) -> io::Result<Response> {
        self.send(r)?;
        self.receive()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "the service was stopped"))
    }

    /// Introduces the client. `Err` contains the reason why the service cannot be used.
    pub fn hello(&mut self, paths: &Paths, interactive: bool) -> io::Result<Result<Hello, String>> {
        match self.request(&Request::Hello { interactive }) {
            Ok(Response::Hello(h)) => Ok(match h.problem(paths) {
                None => Ok(h),
                Some(p) => Err(p),
            }),
            Ok(_) => Ok(Err("the service gives an unexpected answer".into())),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                Ok(Err("the service is another version; restart it".into()))
            }
            Err(e) => Err(e),
        }
    }
}

/// Jobs can delete files: nobody else may start them.
pub fn is_same_user(stream: &UnixStream) -> io::Result<()> {
    let peer = rustix::net::sockopt::socket_peercred(stream)?;
    if peer.uid == rustix::process::getuid() {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}
