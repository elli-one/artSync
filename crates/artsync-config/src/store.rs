use std::fs;
use std::path::{Path, PathBuf};

use crate::{ConfigError, Job, Settings};

/// A loaded job together with its position in the group hierarchy.
#[derive(Debug, Clone)]
pub struct JobEntry {
    /// Group path, e.g. `["NAS", "Photos"]`; empty = not in a group.
    pub group: Vec<String>,
    /// File name without `.json`, unique key within its group.
    pub key: String,
    pub path: PathBuf,
    pub job: Job,
}

impl JobEntry {
    /// Identifier used by the CLI and in logs: `group/subgroup/key`.
    pub fn id(&self) -> String {
        let mut parts = self.group.clone();
        parts.push(self.key.clone());
        parts.join("/")
    }
}

/// Result of reading a job directory: broken files do not prevent the others
/// from loading.
#[derive(Debug, Default)]
pub struct JobTree {
    pub jobs: Vec<JobEntry>,
    pub errors: Vec<ConfigError>,
}

/// Files in the job directory that are not jobs.
const RESERVED: &[&str] = &["group.json"];

pub fn load_job(path: &Path) -> Result<Job, ConfigError> {
    let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_owned(),
        source,
    })?;
    let job: Job = serde_json::from_str(&text).map_err(|source| ConfigError::Json {
        path: path.to_owned(),
        source,
    })?;
    let problems = job.validate();
    if !problems.is_empty() {
        return Err(ConfigError::Invalid {
            path: path.to_owned(),
            problems,
        });
    }
    Ok(job)
}

/// Writes a job atomically (temporary file + rename).
pub fn save_job(path: &Path, job: &Job) -> Result<(), ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    let mut text = serde_json::to_string_pretty(job).map_err(|source| ConfigError::Json {
        path: path.to_owned(),
        source,
    })?;
    text.push('\n');
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(io)?;
    fs::rename(&tmp, path).map_err(io)
}

pub fn load_settings(path: &Path) -> Result<Settings, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|source| ConfigError::Json {
            path: path.to_owned(),
            source,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(source) => Err(ConfigError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Reads all jobs below `root`; folders become groups.
/// A missing directory yields an empty tree.
pub fn load_tree(root: &Path) -> JobTree {
    let mut tree = JobTree::default();
    if root.is_dir() {
        walk(root, &mut Vec::new(), &mut tree);
    }
    tree.jobs
        .sort_by(|a, b| a.group.cmp(&b.group).then(a.key.cmp(&b.key)));
    tree
}

fn walk(dir: &Path, group: &mut Vec<String>, tree: &mut JobTree) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(source) => {
            tree.errors.push(ConfigError::Io {
                path: dir.to_owned(),
                source,
            });
            return;
        }
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            group.push(name);
            walk(&path, group, tree);
            group.pop();
        } else if ft.is_file() && name.ends_with(".json") && !RESERVED.contains(&name.as_str()) {
            match load_job(&path) {
                Ok(job) => tree.jobs.push(JobEntry {
                    group: group.clone(),
                    key: name.trim_end_matches(".json").to_owned(),
                    path,
                    job,
                }),
                Err(err) => tree.errors.push(err),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_with_groups_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        save_job(
            &root.join("NAS/Fotos/photos.json"),
            &Job::new("Photos", "/a", "/b"),
        )
        .unwrap();
        save_job(&root.join("single.json"), &Job::new("Single", "/c", "/d")).unwrap();
        fs::write(root.join("NAS/broken.json"), "{").unwrap();
        fs::write(root.join("NAS/group.json"), "{}").unwrap();

        let tree = load_tree(root);
        let ids: Vec<_> = tree.jobs.iter().map(JobEntry::id).collect();
        assert_eq!(ids, ["single", "NAS/Fotos/photos"]);
        assert_eq!(tree.errors.len(), 1);
    }

    #[test]
    fn missing_settings_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let s = load_settings(&dir.path().join("settings.json")).unwrap();
        assert!(!s.logs.keep_successful);
    }
}
