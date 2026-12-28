//! One line per run in `history.jsonl` in the state directory. Dry runs and runs that were
//! refused before anything was changed are not recorded.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::exec::{Report, RunStatus};
use crate::plan::Plan;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Identifies the job: the same ID may exist in several job directories.
    pub job_file: PathBuf,
    pub job_id: String,
    pub job_name: String,
    pub source: PathBuf,
    pub target: PathBuf,
    /// See [`crate::mounts::Mounts::device_id`].
    pub source_device: Option<String>,
    pub target_device: Option<String>,
    pub started: jiff::Timestamp,
    pub duration_ms: u64,
    pub status: RunStatus,
    /// Why the run was aborted.
    pub reason: Option<String>,
    pub created_dirs: u64,
    pub copied: u64,
    pub overwritten: u64,
    pub deleted: u64,
    /// Not present in the lines of older versions, like the next three.
    #[serde(default)]
    pub renamed: u64,
    #[serde(default)]
    pub hard_links: u64,
    #[serde(default)]
    pub meta_updated: u64,
    #[serde(default)]
    pub dir_times_set: u64,
    pub bytes: u64,
    pub errors: u64,
    pub warnings: u64,
    /// The log of the run, if it was kept.
    #[serde(default)]
    pub log: Option<PathBuf>,
}

impl Record {
    pub fn new(job_file: &Path, plan: &Plan, report: &Report, log: Option<PathBuf>) -> Self {
        let d = &report.done;
        Self {
            job_file: job_file.to_owned(),
            job_id: plan.job_id.clone(),
            job_name: plan.job_name.clone(),
            source: plan.source.clone(),
            target: plan.target.clone(),
            source_device: plan.source_device.clone(),
            target_device: plan.target_device.clone(),
            started: report.started,
            duration_ms: u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX),
            status: report.status(),
            reason: report.aborted.as_ref().map(ToString::to_string),
            created_dirs: d.create_dir.count,
            copied: d.copy_new.count,
            overwritten: d.overwrite.count,
            deleted: d.deletions(),
            renamed: d.rename_case.count,
            hard_links: d.hard_link.count,
            meta_updated: d.update_meta.count,
            dir_times_set: d.set_dir_times.count,
            bytes: d.copy_new.bytes + d.overwrite.bytes,
            errors: report.failures.len() as u64 + report.conflicts,
            warnings: report.warnings.len() as u64,
            log,
        }
    }
}

/// Adds a line. A single write, so parallel runs do not mix their lines.
pub fn append(file: &Path, record: &Record) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    let mut f = OpenOptions::new().create(true).append(true).open(file)?;
    f.write_all(&line)?;
    f.sync_data()
}

/// Assigns the runs of the jobs in the group folder `from` to `to` after it was renamed.
/// Nothing else is changed, also not in lines that cannot be read. No run may end meanwhile.
pub fn rename_group(
    file: &Path,
    (from, from_id): (&Path, &str),
    (to, to_id): (&Path, &str),
) -> io::Result<()> {
    let text = match fs::read(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let rename = |line: &[u8]| -> Option<Vec<u8>> {
        let mut v: serde_json::Value = serde_json::from_slice(line).ok()?;
        let path = PathBuf::from(v.get("job_file")?.as_str()?);
        let path = to.join(path.strip_prefix(from).ok()?);
        v["job_file"] = path.to_str()?.into();
        let id = v.get("job_id").and_then(|i| i.as_str());
        if let Some(rest) = id.and_then(|i| i.strip_prefix(from_id)?.strip_prefix('/')) {
            v["job_id"] = format!("{to_id}/{rest}").into();
        }
        serde_json::to_vec(&v).ok()
    };
    let mut out = Vec::with_capacity(text.len());
    for line in text.split_inclusive(|&b| b == b'\n') {
        match rename(line) {
            Some(l) => {
                out.extend(l);
                out.push(b'\n');
            }
            None => out.extend(line),
        }
    }
    let tmp = file.with_extension("jsonl.tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(&out)?;
    f.sync_data()?;
    // By another program, in spite of everything: its line is worth more than the names.
    if fs::metadata(file)?.len() != text.len() as u64 {
        fs::remove_file(&tmp)?;
        return Err(io::Error::other("a run has just ended"));
    }
    fs::rename(tmp, file)
}

/// All runs, oldest first. Lines that cannot be read are left out.
pub fn all_runs(file: &Path) -> io::Result<Vec<Record>> {
    let text = match fs::read(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    Ok(text
        .split(|&b| b == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect())
}

/// The last run of every job, by job file.
pub fn last_runs(file: &Path) -> io::Result<HashMap<PathBuf, Record>> {
    let runs = all_runs(file)?;
    Ok(runs.into_iter().map(|r| (r.job_file.clone(), r)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_older_versions_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.jsonl");
        // As written before renamed entries, metadata, directory times and logs were added.
        let old = r#"{"job_file":"/j.json","job_id":"j","job_name":"J","source":"/s","target":"/t","source_device":null,"target_device":"uuid:1","started":"2026-12-20T10:00:00Z","duration_ms":5,"status":"success","reason":null,"created_dirs":0,"copied":3,"overwritten":0,"deleted":0,"bytes":7,"errors":0,"warnings":0}"#;
        fs::write(&file, format!("{old}\n")).unwrap();
        let mut r = last_runs(&file)
            .unwrap()
            .remove(Path::new("/j.json"))
            .unwrap();
        assert_eq!((r.copied, r.dir_times_set, r.log.is_none()), (3, 0, true));
        r.dir_times_set = 111;
        append(&file, &r).unwrap();
        assert_eq!(last_runs(&file).unwrap()[Path::new("/j.json")], r);

        // After a group was renamed.
        r.job_file = "/jobs/A/sub/j.json".into();
        r.job_id = "A/sub/j".into();
        append(&file, &r).unwrap();
        r.job_file = "/jobs/AB/j.json".into();
        r.job_id = "AB/j".into();
        append(&file, &r).unwrap();
        let from = (Path::new("/jobs/A"), "A");
        rename_group(&file, from, (Path::new("/jobs/B"), "B")).unwrap();
        let ids: Vec<_> = all_runs(&file)
            .unwrap()
            .into_iter()
            .map(|r| (r.job_file.to_str().unwrap().to_owned(), r.job_id))
            .collect();
        let expected = [
            ("/j.json", "j"),
            ("/j.json", "j"),
            ("/jobs/B/sub/j.json", "B/sub/j"),
            ("/jobs/AB/j.json", "AB/j"),
        ];
        assert_eq!(ids, expected.map(|(f, i)| (f.to_owned(), i.to_owned())));
    }
}
