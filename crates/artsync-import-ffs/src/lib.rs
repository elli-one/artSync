//! Import of FreeFileSync jobs (see `doc/spec/09-freefilesync-import.md`).
//!
//! `read_dir` finds and converts all jobs below a directory, `ImportedJob::write` stores
//! one. The FreeFileSync files are only read. Everything that cannot be taken over, or
//! behaves differently in artsync, is reported as a [`Message`].

mod convert;
mod report;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use artsync_config::{ConfigError, Job, load_job, save_job};

pub use convert::{ConvertedJob, convert};
pub use report::{save_report, write_report};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// Affects what is copied, excluded or deleted, or the job was disabled.
    Warning,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Message {
    pub level: Level,
    pub text: String,
}

/// Why a file, or a folder pair in it, cannot be imported at all.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("not valid UTF-8")]
    Encoding,
    #[error("invalid XML: {0}")]
    Xml(#[from] roxmltree::Error),
    #[error("not a FreeFileSync job: {0}")]
    NotAJob(String),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct ImportedJob {
    /// The FreeFileSync file.
    pub file: PathBuf,
    /// Groups below the job directory.
    pub group: Vec<String>,
    /// File name of the job without `.json`.
    pub key: String,
    pub job: Job,
    pub messages: Vec<Message>,
}

#[derive(Debug, Default)]
pub struct Import {
    pub jobs: Vec<ImportedJob>,
    /// Files, folder pairs and directories that were not imported.
    pub failures: Vec<(PathBuf, ImportError)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Created,
    Overwritten,
    /// The same job already exists.
    Unchanged,
    /// A different job exists and was left alone.
    Kept,
}

impl ImportedJob {
    /// Identifier as used by the CLI: `group/key`.
    pub fn id(&self) -> String {
        let mut parts = self.group.clone();
        parts.push(self.key.clone());
        parts.join("/")
    }

    pub fn path(&self, jobs_dir: &Path) -> PathBuf {
        let mut p = jobs_dir.to_owned();
        p.extend(&self.group);
        p.join(format!("{}.json", self.key))
    }

    /// Stores the job below `jobs_dir`. An existing, different job is only replaced with
    /// `overwrite`. With `dry_run`, nothing is written and the outcome is what would happen.
    pub fn write(
        &self,
        jobs_dir: &Path,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Outcome, ConfigError> {
        let path = self.path(jobs_dir);
        let outcome = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Outcome::Created,
            Err(source) => return Err(ConfigError::Io { path, source }),
            Ok(_) if load_job(&path).is_ok_and(|j| j == self.job) => Outcome::Unchanged,
            Ok(_) if overwrite => Outcome::Overwritten,
            Ok(_) => Outcome::Kept,
        };
        if !dry_run && matches!(outcome, Outcome::Created | Outcome::Overwritten) {
            save_job(&path, &self.job)?;
        }
        Ok(outcome)
    }
}

/// Reads all `.ffs_batch` and `.ffs_gui` files below `root`; folders become groups.
/// Only a missing or unreadable `root` is an error, everything else is part of the result.
pub fn read_dir(root: &Path) -> io::Result<Import> {
    let root = std::path::absolute(root)?;
    fs::read_dir(&root)?;
    let mut import = Import::default();
    walk(&root, &mut Vec::new(), &mut import);
    let mut ids = HashSet::new();
    let failures = &mut import.failures;
    import.jobs.retain(|j| {
        let unique = ids.insert(j.id());
        if !unique {
            let why = format!("another file already yields the job {:?}", j.id());
            failures.push((j.file.clone(), ImportError::Invalid(why)));
        }
        unique
    });
    Ok(import)
}

fn walk(dir: &Path, group: &mut Vec<String>, import: &mut Import) {
    let entries = fs::read_dir(dir).and_then(Iterator::collect::<io::Result<Vec<_>>>);
    let mut entries = match entries {
        Ok(e) => e,
        Err(e) => {
            import.failures.push((dir.to_owned(), e.into()));
            return;
        }
    };
    entries.sort_by_key(fs::DirEntry::file_name);

    let mut dirs = Vec::new();
    // Name without extension → (batch file, GUI file)
    let mut files: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
    for e in entries {
        let path = e.path();
        // Links to directories are not followed, they could form a loop.
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(path);
            continue;
        }
        let ext = path
            .extension()
            .map(|x| x.to_string_lossy().to_ascii_lowercase());
        let batch = match ext.as_deref() {
            Some("ffs_batch") => true,
            Some("ffs_gui") => false,
            _ => continue,
        };
        let Some(stem) = usable_name(path.file_stem()) else {
            import.failures.push((path, unusable_name()));
            continue;
        };
        let slot = files.entry(stem).or_default();
        if batch {
            slot.0 = Some(path);
        } else {
            slot.1 = Some(path);
        }
    }
    for (stem, (batch, gui)) in files {
        let both = batch.is_some() && gui.is_some();
        let Some(file) = batch.or(gui) else { continue };
        match read_file(&file, &stem) {
            Ok(results) => {
                // Several folder pairs form a group with the name of the file.
                let several = results.len() > 1;
                for (i, result) in results.into_iter().enumerate() {
                    let mut c = match result {
                        Ok(c) => c,
                        Err(e) => {
                            import.failures.push((file.clone(), e));
                            continue;
                        }
                    };
                    if both {
                        c.messages.push(Message {
                            level: Level::Note,
                            text: "the .ffs_gui file with the same name was ignored in favour of the .ffs_batch file".into(),
                        });
                    }
                    let mut group = group.clone();
                    let mut key = stem.clone();
                    if several {
                        group.push(stem.clone());
                        key = format!("{stem}-{}", i + 1);
                    }
                    import.jobs.push(ImportedJob {
                        file: file.clone(),
                        group,
                        key,
                        job: c.job,
                        messages: c.messages,
                    });
                }
            }
            Err(e) => import.failures.push((file, e)),
        }
    }
    for path in dirs {
        if let Some(name) = usable_name(path.file_name()) {
            group.push(name);
            walk(&path, group, import);
            group.pop();
        } else {
            import.failures.push((path, unusable_name()));
        }
    }
}

/// Names that `artsync_config::load_tree` would not find again are refused.
fn usable_name(name: Option<&std::ffi::OsStr>) -> Option<String> {
    let name = name?.to_str()?;
    (!name.starts_with('.') && name != "group").then(|| name.to_owned())
}

fn unusable_name() -> ImportError {
    ImportError::Invalid(
        "name cannot be used for a job or group (hidden, \"group\" or not UTF-8)".into(),
    )
}

fn read_file(
    file: &Path,
    name: &str,
) -> Result<Vec<Result<ConvertedJob, ImportError>>, ImportError> {
    let text = String::from_utf8(fs::read(file)?).map_err(|_| ImportError::Encoding)?;
    convert(&text, name, file, &|var| std::env::var(var).ok())
}
