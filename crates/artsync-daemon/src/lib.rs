//! The background service of artsync: runs jobs by schedule and when a device is connected,
//! and on behalf of the GUI, which is its client (see `doc/spec/02-architektur.md`).

pub mod client;
#[cfg(feature = "service")]
pub mod desktop;
pub mod protocol;
#[cfg(feature = "service")]
pub mod scheduler;
#[cfg(feature = "service")]
pub mod server;
#[cfg(feature = "service")]
pub mod systemd;
#[cfg(feature = "service")]
pub mod tray;
