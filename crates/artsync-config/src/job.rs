use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Automation, FORMAT_VERSION, JobIcon, OnConnect};

/// A mirror job: source → target with all its settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub format_version: u32,
    pub name: String,
    pub source: PathBuf,
    pub target: PathBuf,
    #[serde(default)]
    pub target_device: Option<TargetDevice>,
    #[serde(default)]
    pub compare: CompareOptions,
    #[serde(default)]
    pub filter: FilterOptions,
    #[serde(default)]
    pub delete: DeleteOptions,
    #[serde(default)]
    pub metadata: MetadataOptions,
    #[serde(default)]
    pub behaviour: BehaviourOptions,
    #[serde(default)]
    pub safety: SafetyOptions,
    #[serde(default)]
    pub hooks: Hooks,
    /// Not written without need, so that older versions can still read the file.
    #[serde(default, skip_serializing_if = "Automation::is_default")]
    pub automation: Automation,
    #[serde(default)]
    pub logs: JobLogOptions,
    #[serde(default)]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<JobIcon>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub imported_from: Option<PathBuf>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetDevice {
    /// Filesystem UUID as listed in `/dev/disk/by-uuid/`.
    pub fs_uuid: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompareMethod {
    #[default]
    SizeMtime,
    SizeOnly,
    Hash,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CompareOptions {
    pub method: CompareMethod,
    pub mtime_tolerance_ms: u64,
    pub ignore_time_shift_hours: Vec<u32>,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            method: CompareMethod::SizeMtime,
            mtime_tolerance_ms: 2000,
            ignore_time_shift_hours: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilterSyntax {
    /// Globs (`*` stays within one path segment, `**` spans segments).
    #[default]
    Glob,
    /// FreeFileSync syntax (`*` also spans `/`), see spec 09.
    Ffs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FilterOptions {
    pub syntax: FilterSyntax,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub case_sensitive: bool,
    pub delete_excluded_in_target: bool,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
}

impl Default for FilterOptions {
    fn default() -> Self {
        Self {
            syntax: FilterSyntax::Glob,
            include: vec!["*".into()],
            exclude: Vec::new(),
            case_sensitive: false,
            delete_excluded_in_target: false,
            size_min: None,
            size_max: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeleteMode {
    #[default]
    Delete,
    Versioned,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DeleteOptions {
    pub mode: DeleteMode,
    /// Relative to the target (a single path segment) or absolute (separate location).
    pub version_dir: PathBuf,
    pub version_overwritten: bool,
    pub keep_days: u32,
}

impl Default for DeleteOptions {
    fn default() -> Self {
        Self {
            mode: DeleteMode::Delete,
            version_dir: PathBuf::from(".artsync-versions"),
            version_overwritten: false,
            keep_days: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OwnerMode {
    Never,
    #[default]
    IfPossible,
    Always,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MetadataOptions {
    pub times: bool,
    pub mode: bool,
    pub owner: OwnerMode,
    pub xattr: bool,
    pub acl: bool,
}

impl Default for MetadataOptions {
    fn default() -> Self {
        Self {
            times: true,
            mode: true,
            owner: OwnerMode::IfPossible,
            xattr: false,
            acl: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SymlinkMode {
    #[default]
    CopyLink,
    Follow,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FsyncMode {
    PerFile,
    #[default]
    EndOfRun,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnTargetFull {
    #[default]
    Pause,
    Abort,
}

/// How to write to targets that cannot keep up, e.g. USB hard disks with SMR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SlowTarget {
    /// Normal writing through the cache of the system.
    #[default]
    Off,
    /// Never more than one block that is not on the device yet; one file at a time.
    Bounded,
    /// Also wait when the disk collapses, and copy new files before changed ones.
    Smr,
    /// Decided by the device and its behaviour.
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BehaviourOptions {
    pub symlinks: SymlinkMode,
    pub one_filesystem: bool,
    pub hardlinks: bool,
    pub parallel_copies: u32,
    pub fsync: FsyncMode,
    pub on_target_full: OnTargetFull,
    pub slow_target: SlowTarget,
    /// Block size for slow targets.
    pub slow_block_mib: u32,
    /// Wait when a slow target collapses.
    pub slow_pause_s: u32,
    /// Do not scan the target, but compare with its state after the last run.
    pub fast_mode: bool,
    /// In fast mode, scan the target nevertheless in every n-th run.
    pub full_scan_every: u32,
    /// Read every copy again and compare it with the source. Not written without need, so
    /// that older versions can still read the file.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub verify: bool,
    pub retry: u32,
    pub retry_delay_s: u32,
}

impl Default for BehaviourOptions {
    fn default() -> Self {
        Self {
            symlinks: SymlinkMode::CopyLink,
            one_filesystem: true,
            hardlinks: false,
            parallel_copies: 2,
            fsync: FsyncMode::EndOfRun,
            on_target_full: OnTargetFull::Pause,
            slow_target: SlowTarget::Off,
            slow_block_mib: 16,
            slow_pause_s: 30,
            fast_mode: false,
            full_scan_every: 10,
            verify: false,
            retry: 0,
            retry_delay_s: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SafetyOptions {
    pub max_delete_percent: u8,
    pub abort_if_source_empty: bool,
}

impl Default for SafetyOptions {
    fn default() -> Self {
        Self {
            max_delete_percent: 20,
            abort_if_source_empty: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Hooks {
    /// Shell commands run before source and target are scanned. If one fails, the run
    /// does not start.
    pub pre: Vec<String>,
    /// Shell commands run after a run with the result `success` or `warnings`.
    pub post_success: Vec<String>,
    /// Shell commands run after a run that failed, was aborted or did not start.
    pub post_error: Vec<String>,
    /// Shell commands run at the end, whatever the result; after the two above.
    pub post: Vec<String>,
    /// Each command is stopped after this time; 0 = no limit.
    pub timeout_s: u32,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            pre: Vec::new(),
            post_success: Vec::new(),
            post_error: Vec::new(),
            post: Vec::new(),
            timeout_s: 3600,
        }
    }
}

impl Hooks {
    pub fn is_empty(&self) -> bool {
        self.all().iter().all(|(_, c)| c.is_empty())
    }

    /// All commands in the order in which they are run, with a description of when.
    pub fn all(&self) -> [(&'static str, &[String]); 4] {
        [
            ("before the scan", &self.pre),
            ("after success", &self.post_success),
            ("after an error", &self.post_error),
            ("after the run", &self.post),
        ]
    }

    /// The commands to be run after a run with this status, see `ARTSYNC_STATUS`.
    pub fn after(&self, status: &str) -> impl Iterator<Item = &String> {
        let conditional = match status {
            "success" | "warnings" => &self.post_success,
            _ => &self.post_error,
        };
        conditional.iter().chain(&self.post)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct JobLogOptions {
    /// `None` = use the global setting from `settings.json`.
    pub keep_successful: Option<bool>,
}

impl Job {
    /// Creates a job with default settings.
    pub fn new(
        name: impl Into<String>,
        source: impl Into<PathBuf>,
        target: impl Into<PathBuf>,
    ) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            name: name.into(),
            source: source.into(),
            target: target.into(),
            target_device: None,
            compare: CompareOptions::default(),
            filter: FilterOptions::default(),
            delete: DeleteOptions::default(),
            metadata: MetadataOptions::default(),
            behaviour: BehaviourOptions::default(),
            safety: SafetyOptions::default(),
            hooks: Hooks::default(),
            automation: Automation::default(),
            logs: JobLogOptions::default(),
            notes: String::new(),
            icon: None,
            enabled: true,
            imported_from: None,
        }
    }

    /// Checks the job for semantic errors. An empty list means the job is valid.
    ///
    /// Only checks what can be determined without touching the filesystem; whether
    /// source and target exist is checked by the core before a run.
    pub fn validate(&self) -> Vec<String> {
        let mut p = Vec::new();
        if self.format_version != FORMAT_VERSION {
            p.push(format!(
                "format_version {} is not supported (expected {FORMAT_VERSION})",
                self.format_version
            ));
        }
        if self.name.trim().is_empty() {
            p.push("name must not be empty".into());
        }
        for (label, path) in [("source", &self.source), ("target", &self.target)] {
            if !path.is_absolute() {
                p.push(format!(
                    "{label} must be an absolute path: {}",
                    path.display()
                ));
            }
        }
        if self.source.is_absolute() && self.target.is_absolute() {
            let s = normalize(&self.source);
            let t = normalize(&self.target);
            if s == t {
                p.push("source and target are the same path".into());
            } else if t.starts_with(&s) {
                p.push("target lies inside source".into());
            } else if s.starts_with(&t) {
                p.push("source lies inside target".into());
            }
        }
        if self.behaviour.parallel_copies == 0 {
            p.push("behaviour.parallel_copies must be at least 1".into());
        }
        if self.behaviour.full_scan_every == 0 {
            p.push("behaviour.full_scan_every must be at least 1".into());
        }
        if !(1..=1024).contains(&self.behaviour.slow_block_mib) {
            p.push("behaviour.slow_block_mib must be between 1 and 1024".into());
        }
        if self.safety.max_delete_percent > 100 {
            p.push("safety.max_delete_percent must be between 0 and 100".into());
        }
        if let (Some(min), Some(max)) = (self.filter.size_min, self.filter.size_max)
            && min > max
        {
            p.push("filter.size_min is larger than filter.size_max".into());
        }
        if self.delete.mode == DeleteMode::Versioned {
            let v = &self.delete.version_dir;
            let relative_ok = !v.is_absolute()
                && v.components().count() == 1
                && matches!(v.components().next(), Some(Component::Normal(_)));
            if !v.is_absolute() && !relative_ok {
                p.push(format!(
                    "delete.version_dir must be a single folder name or an absolute path: {}",
                    v.display()
                ));
            }
        }
        if let Some(dev) = &self.target_device
            && dev.fs_uuid.trim().is_empty()
        {
            p.push("target_device.fs_uuid must not be empty".into());
        }
        if self.automation.on_connect != OnConnect::Nothing && self.target_device.is_none() {
            p.push("automation.on_connect needs target_device, to recognize the device".into());
        }
        if let Some(s) = &self.automation.schedule {
            p.extend(s.validate());
        }
        p
    }
}

/// Lexical normalization (no filesystem access): removes `.` and resolves `..`.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let j = Job::new("Home", "/home/user", "/media/user/usb-backup/home");
        assert!(j.validate().is_empty(), "{:?}", j.validate());
    }

    #[test]
    fn minimal_json_uses_defaults() {
        let j: Job =
            serde_json::from_str(r#"{"format_version":1,"name":"x","source":"/a","target":"/b"}"#)
                .unwrap();
        assert_eq!(j.delete.mode, DeleteMode::Delete);
        assert_eq!(j.behaviour.fsync, FsyncMode::EndOfRun);
        assert_eq!(j.filter.include, vec!["*"]);
        assert!(j.enabled);
    }

    #[test]
    fn unknown_field_is_rejected() {
        let r: Result<Job, _> = serde_json::from_str(
            r#"{"format_version":1,"name":"x","source":"/a","target":"/b","sorce":"/c"}"#,
        );
        assert!(r.is_err());
    }

    #[test]
    fn overlap_is_detected() {
        let j = Job::new("x", "/home/user", "/home/user/backup");
        assert!(j.validate().iter().any(|e| e.contains("inside source")));
        let j = Job::new("x", "/home/user/backup/..", "/home/user");
        assert!(j.validate().iter().any(|e| e.contains("same path")));
        let j = Job::new("x", "/home/user2", "/home/user");
        assert!(j.validate().is_empty(), "prefix of a name is not overlap");
    }

    #[test]
    fn relative_paths_are_rejected() {
        let j = Job::new("x", "home", "/b");
        assert_eq!(j.validate().len(), 1);
    }

    #[test]
    fn version_dir_rules() {
        let mut j = Job::new("x", "/a", "/b");
        j.delete.mode = DeleteMode::Versioned;
        j.delete.version_dir = "a/b".into();
        assert!(!j.validate().is_empty());
        j.delete.version_dir = "/archive/versions".into();
        assert!(j.validate().is_empty());
        j.delete.version_dir = "..".into();
        assert!(!j.validate().is_empty());
    }

    #[test]
    fn roundtrip() {
        let j = Job::new("Home → USB", "/home/user", "/media/b");
        let s = serde_json::to_string_pretty(&j).unwrap();
        let back: Job = serde_json::from_str(&s).unwrap();
        assert_eq!(j, back);
    }
}
