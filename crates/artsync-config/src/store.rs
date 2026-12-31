use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Color, ConfigError, GroupColors, Job, Paths, Schedule, Settings};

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
    /// The groups that have a `group.json`.
    pub groups: BTreeMap<Vec<String>, GroupOptions>,
    /// All groups, also those without jobs.
    pub folders: BTreeSet<Vec<String>>,
    pub errors: Vec<ConfigError>,
}

impl JobTree {
    /// The colors of a group. Whatever it does not set is that of the group above.
    pub fn colors(&self, group: &[String]) -> GroupColors {
        let mut c = GroupColors::default();
        for n in 1..=group.len() {
            if let Some(o) = self.groups.get(&group[..n]) {
                c.background = o.background.or(c.background);
                c.text = o.text.or(c.text);
            }
        }
        c
    }

    /// After how many days without a successful run the jobs of a group are outdated. The
    /// closest group that sets it decides, otherwise `default`. `None` = never.
    pub fn outdated_days(&self, group: &[String], default: u32) -> Option<u32> {
        let own = (1..=group.len()).rev().find_map(|n| {
            let options = self.groups.get(&group[..n])?;
            options.outdated_days
        });
        Some(own.unwrap_or(default)).filter(|&n| n > 0)
    }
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

/// A name for a job file or group that is allowed everywhere and not hidden.
pub fn is_valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name == name.trim()
        && !name.starts_with('.')
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
        && name.len() <= 200
        && !RESERVED.contains(&format!("{name}.json").as_str())
}

/// The file for a job in `group` (`["NAS", "Photos"]`).
pub fn job_file(root: &Path, group: &[String], key: &str) -> PathBuf {
    let mut p = root.to_owned();
    p.extend(group);
    p.join(format!("{key}.json"))
}

/// Like `save_job`, but fails if the file exists.
pub fn create_job(path: &Path, job: &Job) -> Result<(), ConfigError> {
    // Decides who wins if two programs do this at the same time.
    reserve(path)?;
    save_job(path, job)
}

fn reserve(path: &Path) -> Result<(), ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    fs::File::create_new(path).map(drop).map_err(io)
}

/// Moves a job file to another group or gives it another name. Fails if the new file exists.
pub fn move_job(from: &Path, to: &Path) -> Result<(), ConfigError> {
    // Also makes sure that there is something to move.
    load_job(from)?;
    reserve(to)?;
    if let Err(source) = fs::rename(from, to) {
        // Only the empty file from above.
        let _ = fs::remove_file(to);
        return Err(ConfigError::Io {
            path: from.to_owned(),
            source,
        });
    }
    forget(from);
    Ok(())
}

pub fn remove_job(path: &Path) -> Result<(), ConfigError> {
    fs::remove_file(path).map_err(|source| ConfigError::Io {
        path: path.to_owned(),
        source,
    })?;
    forget(path);
    Ok(())
}

/// Takes a job or group that no longer exists out of the order of the group above. Without this, only a
/// message about it would remain.
fn forget(path: &Path) {
    let name = path.file_name().and_then(|n| n.to_str());
    let (Some(dir), Some(name)) = (path.parent(), name) else {
        return;
    };
    let key = name.strip_suffix(".json").unwrap_or(name);
    let file = dir.join("group.json");
    let options = fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str::<GroupOptions>(&t).ok());
    let Some(mut options) = options else { return };
    let before = options.order.len();
    // A job and a subgroup may have the same name.
    if !dir.join(key).is_dir() && !dir.join(format!("{key}.json")).exists() {
        options.order.retain(|o| key != o.as_str());
    }
    if options.order.len() != before
        && let Ok(text) = serde_json::to_string_pretty(&options)
    {
        let _ = write_atomically(&file, &text);
    }
}

fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, format!("{text}\n"))?;
    fs::rename(&tmp, path)
}

/// Layout of the GUI (`~/.config/artsync/ui-state.json`). Nothing in it is important, so
/// whatever cannot be read is replaced by default values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    /// Width and height of the window.
    pub window: Option<[f32; 2]>,
    /// Widths of the columns per view.
    pub columns: BTreeMap<String, Vec<f32>>,
    /// Column of the job list and whether it is in descending order; `None` = the order in
    /// which groups are run.
    pub sort: Option<(String, bool)>,
    /// Groups that are closed in the job list.
    pub closed_groups: BTreeSet<String>,
    /// Show plans as a tree?
    pub tree: bool,
    /// Kinds of actions that are hidden, per job.
    pub hidden: BTreeMap<String, BTreeSet<String>>,
    pub look: Look,
    /// Show the plan before every run, even if no safety rule is violated.
    pub confirm_run: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// The colors of the window, each in a light and a dark version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Palette {
    #[default]
    Standard,
    Slate,
    Nord,
    Solarized,
    Forest,
}

/// Appearance of the GUI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub theme: Theme,
    pub palette: Palette,
    /// Size of everything; 1 is normal.
    pub zoom: f32,
    pub table_font: f32,
    /// Height of a table row in addition to the text.
    pub row_space: f32,
    pub row_frames: bool,
}

impl Look {
    pub const ZOOM: std::ops::RangeInclusive<f32> = 0.5..=3.0;
    pub const TABLE_FONT: std::ops::RangeInclusive<f32> = 9.0..=28.0;
    pub const ROW_SPACE: std::ops::RangeInclusive<f32> = 2.0..=30.0;

    /// The file may have been edited by hand.
    fn limit(&mut self) {
        for (value, range) in [
            (&mut self.zoom, Self::ZOOM),
            (&mut self.table_font, Self::TABLE_FONT),
            (&mut self.row_space, Self::ROW_SPACE),
        ] {
            *value = value.clamp(*range.start(), *range.end());
        }
    }
}

impl Default for Look {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            palette: Palette::Standard,
            zoom: 1.0,
            table_font: 14.0,
            row_space: 12.0,
            row_frames: true,
        }
    }
}

pub fn load_ui_state(path: &Path) -> UiState {
    let mut state: UiState = fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    state.look.limit();
    state
}

pub fn save_ui_state(path: &Path, state: &UiState) -> Result<(), ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    let text = serde_json::to_string_pretty(state).map_err(|source| ConfigError::Json {
        path: path.to_owned(),
        source,
    })?;
    write_atomically(path, &text).map_err(io)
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

pub fn save_settings(path: &Path, settings: &Settings) -> Result<(), ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|source| ConfigError::Json {
        path: path.to_owned(),
        source,
    })?;
    write_atomically(path, &text).map_err(io)
}

/// Optional settings of a group, `group.json` in its folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GroupOptions {
    /// Jobs (file names without `.json`) and subgroups in the order in which they are run.
    /// Everything else follows: first the jobs, then the subgroups, by name.
    pub order: Vec<String>,
    /// Run the jobs one after the other. Otherwise, those with different target devices run
    /// at the same time.
    #[serde(skip_serializing_if = "is_true")]
    pub run_sequential: bool,
    /// When all jobs of the group run, including those in subgroups.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    /// Colors of the jobs in the job list, including those in subgroups.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<Color>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<Color>,
    /// Instead of the global setting, including subgroups; 0 = never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outdated_days: Option<u32>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(b: &bool) -> bool {
    *b
}

impl Default for GroupOptions {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            run_sequential: true,
            schedule: None,
            background: None,
            text: None,
            outdated_days: None,
        }
    }
}

/// Creates a group without jobs, and those above it. Fails if it exists.
pub fn create_group(root: &Path, group: &[String]) -> Result<(), ConfigError> {
    let mut path = root.to_owned();
    path.extend(group);
    let io = |source| ConfigError::Io {
        path: path.clone(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    fs::create_dir(&path).map_err(io)
}

/// Gives a group another name within the same group above. Returns its new path.
pub fn rename_group(root: &Path, group: &[String], name: &str) -> Result<Vec<String>, ConfigError> {
    let mut from = root.to_owned();
    from.extend(group);
    let io = |source: std::io::Error| ConfigError::Io {
        path: from.clone(),
        source,
    };
    let Some((old, parent)) = group.split_last().filter(|_| is_valid_name(name)) else {
        return Err(io(std::io::ErrorKind::InvalidInput.into()));
    };
    let renamed = [parent, &[name.to_owned()]].concat();
    if name == old {
        return Ok(renamed);
    }
    let to = from.with_file_name(name);
    // An empty folder would be replaced.
    if to.symlink_metadata().is_ok() {
        return Err(ConfigError::Io {
            path: to,
            source: std::io::ErrorKind::AlreadyExists.into(),
        });
    }
    fs::rename(&from, &to).map_err(io)?;
    // It keeps its place in the order of the group above. If there is a job with the old name,
    // the entry stays for that one.
    let options = from.with_file_name("group.json");
    let has_job = from.with_file_name(format!("{old}.json")).exists();
    if options.exists() && !has_job {
        change_group(root, parent, |o| {
            for entry in o.order.iter_mut().filter(|e| *e == old) {
                name.clone_into(entry);
            }
        })?;
    }
    Ok(renamed)
}

/// Removes a group with its settings. Fails if anything else is in its folder.
pub fn remove_group(root: &Path, group: &[String]) -> Result<(), ConfigError> {
    let mut path = root.to_owned();
    path.extend(group);
    let io = |source| ConfigError::Io {
        path: path.clone(),
        source,
    };
    if group.is_empty() {
        return Err(io(std::io::ErrorKind::InvalidInput.into()));
    }
    for e in fs::read_dir(&path).map_err(io)? {
        if e.map_err(io)?.file_name() != "group.json" {
            return Err(io(std::io::ErrorKind::DirectoryNotEmpty.into()));
        }
    }
    match fs::remove_file(path.join("group.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(e)),
        _ => {}
    }
    fs::remove_dir(&path).map_err(io)?;
    // It may be in the order of the group above.
    forget(&path);
    Ok(())
}

/// Changes the settings of a group in its file as it is now.
pub fn change_group(
    root: &Path,
    group: &[String],
    change: impl FnOnce(&mut GroupOptions),
) -> Result<(), ConfigError> {
    let mut path = root.to_owned();
    path.extend(group);
    path.push("group.json");
    let io = |source| ConfigError::Io {
        path: path.clone(),
        source,
    };
    let json = |source| ConfigError::Json {
        path: path.clone(),
        source,
    };
    let mut options = match fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).map_err(json)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => GroupOptions::default(),
        Err(e) => return Err(io(e)),
    };
    change(&mut options);
    let text = serde_json::to_string_pretty(&options).map_err(json)?;
    write_atomically(&path, &text).map_err(io)
}

/// Changes as soon as a job, a group or the settings change. Only looks at the metadata.
pub fn config_signature(paths: &Paths) -> u64 {
    let mut h = DefaultHasher::new();
    let mut dirs = vec![paths.jobs_dir()];
    let stat = |p: &Path, h: &mut DefaultHasher| {
        if let Ok(m) = p.metadata() {
            (m.len(), m.modified().ok()).hash(h);
        }
    };
    while let Some(d) = dirs.pop() {
        let entries = fs::read_dir(&d).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|e| e.path()).collect();
        names.sort();
        for p in names {
            p.hash(&mut h);
            if p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                dirs.push(p);
            } else {
                stat(&p, &mut h);
            }
        }
    }
    stat(&paths.settings_file(), &mut h);
    h.finish()
}

/// Reads the settings of a group. Problems are reported, but do not hide the jobs.
fn group_options(dir: &Path, names: &[String], tree: &mut JobTree) -> Option<GroupOptions> {
    let errors = &mut tree.errors;
    let path = dir.join("group.json");
    let text = match fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(source) => {
            errors.push(ConfigError::Io { path, source });
            return None;
        }
        Ok(t) => t,
    };
    let options: GroupOptions = match serde_json::from_str(&text) {
        Ok(o) => o,
        Err(source) => {
            errors.push(ConfigError::Json { path, source });
            return None;
        }
    };
    let unknown = options.order.iter().filter(|o| !names.contains(o));
    let problems: Vec<_> = unknown
        .map(|o| format!("order: there is no job or group {o:?} here"))
        .chain(options.schedule.iter().flat_map(Schedule::validate))
        .collect();
    if !problems.is_empty() {
        errors.push(ConfigError::Invalid { path, problems });
    }
    Some(options)
}

/// Reads all jobs below `root`; folders become groups. The jobs are in the order in which
/// a group runs them.
/// A missing directory yields an empty tree.
pub fn load_tree(root: &Path) -> JobTree {
    let mut tree = JobTree::default();
    if root.is_dir() {
        walk(root, &mut Vec::new(), &mut tree);
    }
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
    let name_of = |e: &fs::DirEntry| {
        let name = e.file_name().to_string_lossy().into_owned();
        match name.strip_suffix(".json") {
            Some(key) if !e.path().is_dir() => key.to_owned(),
            _ => name,
        }
    };
    let names: Vec<_> = entries.iter().map(name_of).collect();
    let options = group_options(dir, &names, tree);
    let order = options.as_ref().map_or(Vec::new(), |o| o.order.clone());
    if let Some(o) = options {
        tree.groups.insert(group.clone(), o);
    }
    entries.sort_by_cached_key(|e| {
        let name = name_of(e);
        let rank = order.iter().position(|o| *o == name);
        (rank.unwrap_or(usize::MAX), e.path().is_dir(), name)
    });
    for e in entries {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            group.push(name);
            tree.folders.insert(group.clone());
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
    fn groups_without_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let root = &dir.path().join("jobs");
        let names = |p: &str| p.split('/').map(str::to_owned).collect::<Vec<_>>();
        create_group(root, &names("Old disks/2019")).unwrap();
        assert!(create_group(root, &names("Old disks")).is_err());
        let tree = load_tree(root);
        assert!(tree.jobs.is_empty() && tree.errors.is_empty());
        let folders: Vec<_> = tree.folders.iter().map(|f| f.join("/")).collect();
        assert_eq!(folders, ["Old disks", "Old disks/2019"]);

        fs::write(root.join("group.json"), r#"{"order": ["Old disks"]}"#).unwrap();
        change_group(root, &names("Old disks/2019"), |g| g.run_sequential = false).unwrap();
        // Not empty.
        assert!(remove_group(root, &names("Old disks")).is_err());
        let broken = root.join("Old disks/2019/broken.json");
        fs::write(&broken, "{").unwrap();
        assert!(remove_group(root, &names("Old disks/2019")).is_err());
        assert!(root.join("Old disks/2019/group.json").exists());
        fs::remove_file(broken).unwrap();
        remove_group(root, &names("Old disks/2019")).unwrap();
        remove_group(root, &names("Old disks")).unwrap();
        assert!(remove_group(root, &[]).is_err());
        let tree = load_tree(root);
        assert!(tree.folders.is_empty() && tree.errors.is_empty());
    }

    #[test]
    fn renaming_a_group() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in ["a/x", "b/sub/y", "c/z"] {
            save_job(&root.join(format!("{f}.json")), &Job::new(f, "/a", "/b")).unwrap();
        }
        fs::write(root.join("group.json"), r#"{"order": ["c", "b", "a"]}"#).unwrap();
        let b = ["b".to_owned()];
        change_group(root, &b, |g| {
            g.text = Some(Color::Red);
            g.background = Some(Color::Blue);
        })
        .unwrap();
        let sub = ["new".to_owned(), "sub".to_owned()];
        fs::create_dir(root.join("empty")).unwrap();
        for taken in ["a", "empty", "", "x/y", ".."] {
            assert!(rename_group(root, &b, taken).is_err(), "{taken}");
        }
        assert_eq!(rename_group(root, &b, "new").unwrap(), sub[..1]);
        change_group(root, &sub, |g| g.text = Some(Color::Green)).unwrap();
        let tree = load_tree(root);
        let ids: Vec<_> = tree.jobs.iter().map(JobEntry::id).collect();
        assert_eq!(ids, ["c/z", "new/sub/y", "a/x"]);
        assert!(tree.errors.is_empty(), "{:?}", tree.errors);
        // Colors apply to subgroups, too.
        let c = tree.colors(&sub);
        assert_eq!(
            (c.background, c.text),
            (Some(Color::Blue), Some(Color::Green))
        );
        assert_eq!(tree.colors(&["a".to_owned()]), GroupColors::default());
    }

    #[test]
    fn when_a_group_is_outdated() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = |p: &str| -> Vec<String> { p.split('/').map(str::to_owned).collect() };
        create_group(root, &g("a/b/c")).unwrap();
        create_group(root, &g("off")).unwrap();
        change_group(root, &g("a"), |o| o.outdated_days = Some(30)).unwrap();
        change_group(root, &g("a/b/c"), |o| o.outdated_days = Some(1)).unwrap();
        change_group(root, &g("off"), |o| o.outdated_days = Some(0)).unwrap();
        let tree = load_tree(root);
        assert!(tree.errors.is_empty(), "{:?}", tree.errors);
        for (group, days) in [
            (vec![], Some(7)),
            (g("other"), Some(7)),
            (g("a"), Some(30)),
            (g("a/b"), Some(30)),
            (g("a/b/c"), Some(1)),
            (g("off"), None),
        ] {
            assert_eq!(tree.outdated_days(&group, 7), days, "{group:?}");
        }
        assert_eq!(tree.outdated_days(&[], 0), None);
        // Older versions do not know the setting.
        let text = serde_json::to_string(&Settings::default()).unwrap();
        assert!(!text.contains("outdated"), "{text}");
    }

    #[test]
    fn order_of_a_group() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in ["a", "b", "c", "sub/x", "sub/y", "zero/z"] {
            let job = Job::new(f, "/a", "/b");
            save_job(&root.join(format!("{f}.json")), &job).unwrap();
        }
        let ids = |tree: &JobTree| tree.jobs.iter().map(JobEntry::id).collect::<Vec<_>>();
        assert_eq!(
            ids(&load_tree(root)),
            ["a", "b", "c", "sub/x", "sub/y", "zero/z"]
        );
        let write = |p: &str, text: &str| fs::write(root.join(p), text).unwrap();
        write("group.json", r#"{"order": ["zero", "c"]}"#);
        write("sub/group.json", r#"{"order": ["y"]}"#);
        let tree = load_tree(root);
        assert_eq!(ids(&tree), ["zero/z", "c", "a", "b", "sub/y", "sub/x"]);
        assert!(tree.errors.is_empty());
        // A mistake is reported, but no job is lost.
        write("group.json", r#"{"order": ["d"]}"#);
        write("sub/group.json", r#"{"schedule": 1}"#);
        let tree = load_tree(root);
        assert_eq!((tree.jobs.len(), tree.errors.len()), (6, 2));
        // The rest of the file is kept.
        write("sub/group.json", r#"{"order": ["y"]}"#);
        change_group(root, &["sub".to_owned()], |g| {
            g.schedule = Some(Schedule::new(crate::When::Hours { hours: 5 }));
        })
        .unwrap();
        let tree = load_tree(root);
        let sub = &tree.groups[&vec!["sub".to_owned()]];
        assert_eq!(sub.order, ["y"]);
        assert!(sub.run_sequential && sub.schedule.is_some());
    }

    #[test]
    fn creating_moving_and_removing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let group = ["G".to_owned(), "H".to_owned()];
        let (a, b) = (job_file(root, &[], "a"), job_file(root, &group, "b"));
        let job = Job::new("a", "/a", "/b");
        create_job(&a, &job).unwrap();
        assert!(create_job(&a, &Job::new("x", "/x", "/y")).is_err());
        assert_eq!(load_job(&a).unwrap(), job);
        create_job(&job_file(root, &[], "z"), &job).unwrap();
        fs::write(root.join("group.json"), r#"{"order": ["z", "a"]}"#).unwrap();
        assert!(move_job(&a, &job_file(root, &[], "z")).is_err());
        assert!(a.exists());
        move_job(&a, &b).unwrap();
        assert!(!a.exists());
        assert!(move_job(&a, &root.join("c.json")).is_err());
        assert!(!root.join("c.json").exists());
        let tree = load_tree(root);
        assert!(tree.errors.is_empty(), "{:?}", tree.errors);
        assert_eq!(tree.jobs[0].id(), "z");
        assert_eq!(tree.jobs[1].id(), "G/H/b");
        remove_job(&b).unwrap();
        assert_eq!(load_tree(root).jobs.len(), 1);
        for (name, ok) in [
            ("a b", true),
            ("a/b", false),
            (".a", false),
            ("", false),
            ("group", false),
        ] {
            assert_eq!(is_valid_name(name), ok, "{name}");
        }
    }

    #[test]
    fn missing_settings_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let s = load_settings(&dir.path().join("settings.json")).unwrap();
        assert!(!s.logs.keep_successful);
    }
}
