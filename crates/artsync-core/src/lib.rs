//! Core of artsync: scan, compare, plan and execute.
//!
//! `scan`, `compare` and `plan` only read. All changes to a target are made by `exec`,
//! which refuses plans that violate a safety rule (`safety`).

pub mod compare;
mod contents;
pub mod engine;
pub mod entry;
pub mod exec;
pub mod filter;
pub mod format;
pub mod history;
pub mod hooks;
pub mod lock;
pub mod log;
mod log_html;
pub mod mounts;
pub mod names;
pub mod plan;
pub mod queue;
pub mod runs;
pub mod safety;
pub mod saved;
pub mod scan;
pub mod schedule;
pub mod session;
pub mod storage;
pub mod target;
mod target_fs;
pub mod task;
mod throttle;
mod versions;
mod xattr;

pub use compare::{Comparison, DiffItem, DiffKind, DiffReasons, compare};
pub use entry::{Entry, Kind, Timestamp};
pub use exec::{Report, RunControl, RunError, RunStatus, execute};
pub use filter::{Filter, FilterError, Rule, exclude_pattern};
pub use plan::{Action, Plan, PlanError, PlanItem, PlanOptions, plan_job};
pub use safety::Allow;
pub use scan::{ScanError, ScanOptions, ScanResult, ScanStats, scan};
pub use target::TargetInfo;
