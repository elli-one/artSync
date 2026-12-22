//! Past runs from the history and the logs.

use std::io;
use std::path::{Path, PathBuf};

use crate::history::{self, Record};
use crate::log;

/// A run from the history or, if it did not get there, from its log.
#[derive(Debug, Clone)]
pub struct Run {
    pub started: jiff::Timestamp,
    pub job_file: PathBuf,
    pub job_id: String,
    pub job_name: String,
    pub status: String,
    pub record: Option<Record>,
    pub log: Option<PathBuf>,
}

impl Run {
    /// `spec` is an ID, a group, the name of a job or the path of a job file.
    pub fn matches(&self, spec: &str) -> bool {
        let group = spec.trim_end_matches('/');
        self.job_id == spec
            || self.job_name == spec
            || self
                .job_id
                .strip_prefix(group)
                .is_some_and(|r| r.starts_with('/'))
            || (spec.ends_with(".json")
                && std::fs::canonicalize(spec).is_ok_and(|p| p == self.job_file))
    }
}

/// Oldest first.
pub fn all(history_file: &Path, logs_dirs: &[PathBuf]) -> io::Result<Vec<Run>> {
    let mut runs: Vec<Run> = history::all_runs(history_file)?
        .into_iter()
        .map(|r| Run {
            started: r.started,
            job_file: r.job_file.clone(),
            job_id: r.job_id.clone(),
            job_name: r.job_name.clone(),
            status: r.status.to_string(),
            log: r.log.clone().filter(|l| l.exists()),
            record: Some(r),
        })
        .collect();
    let known: std::collections::HashSet<PathBuf> = runs
        .iter()
        .filter_map(|r| Some(r.log.as_ref()?.with_extension("")))
        .collect();
    // Runs that crashed or did not start after the commands of the job.
    let mut logs = Vec::new();
    for dir in logs_dirs {
        logs.extend(log::list(dir)?);
    }
    runs.extend(
        logs.into_iter()
            .filter(|l| !known.contains(&l.file.with_extension("")))
            .map(|l| Run {
                started: l.started,
                job_file: l.job_file,
                job_id: l.job_id,
                job_name: l.job_name,
                status: l.status,
                record: None,
                log: Some(l.file),
            }),
    );
    runs.sort_by_key(|r| r.started);
    Ok(runs)
}
