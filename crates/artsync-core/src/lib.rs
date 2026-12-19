//! Core of artsync: scan, compare, plan and execute.
//!
//! Implemented so far: filters (`filter`) and the scanner (`scan`), roadmap phase 1.

pub mod entry;
pub mod filter;
pub mod scan;

pub use entry::{Entry, Kind, Timestamp};
pub use filter::{Filter, FilterError};
pub use scan::{ScanError, ScanOptions, ScanResult, ScanStats, scan};
