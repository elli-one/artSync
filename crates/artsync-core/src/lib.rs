//! Core of artsync: scan, compare, plan and execute.
//!
//! Implemented so far: filters (`filter`), the scanner (`scan`), the comparison
//! (`compare`) and the plan (`plan`), i.e. roadmap phases 1 and 2. Nothing in here
//! writes to source or target yet.

pub mod compare;
pub mod entry;
pub mod filter;
pub mod format;
pub mod plan;
pub mod scan;
pub mod target;
mod xattr;

pub use compare::{Comparison, DiffItem, DiffKind, DiffReasons, compare};
pub use entry::{Entry, Kind, Timestamp};
pub use filter::{Filter, FilterError};
pub use plan::{Action, Plan, PlanError, PlanItem, PlanOptions, plan_job};
pub use scan::{ScanError, ScanOptions, ScanResult, ScanStats, scan};
pub use target::TargetInfo;
