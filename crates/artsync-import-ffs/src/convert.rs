//! Conversion of one FreeFileSync file.

use std::path::{Path, PathBuf};

use artsync_config::{CompareMethod, DeleteMode, FilterSyntax, Job, SymlinkMode};
use roxmltree::{Document, Node};

use crate::{ImportError, Level, Message};

/// The format the import was developed with.
const KNOWN_FORMAT: &str = "23";

#[derive(Debug, Clone)]
pub struct ConvertedJob {
    pub job: Job,
    pub messages: Vec<Message>,
}

/// Converts a FreeFileSync file; the result has one element per folder pair. `env` looks
/// up environment variables for macros in paths (`%HOME%`).
pub fn convert(
    xml: &str,
    name: &str,
    file: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<Result<ConvertedJob, ImportError>>, ImportError> {
    let doc = Document::parse(xml.trim_start_matches('\u{feff}'))?;
    let root = doc.root_element();
    if root.tag_name().name() != "FreeFileSync" {
        return Err(ImportError::NotAJob(format!(
            "root element is <{}>",
            root.tag_name().name()
        )));
    }
    if !matches!(root.attribute("XmlType"), Some("GUI" | "BATCH")) {
        return Err(ImportError::NotAJob(format!(
            "XmlType is {:?}",
            root.attribute("XmlType").unwrap_or_default()
        )));
    }

    let mut common = Draft::new(Job::new(name, "", ""));
    common.job.imported_from = Some(file.to_owned());
    common.job.filter.syntax = FilterSyntax::Ffs;
    common.general(root);
    if let Some(n) = child(root, "Compare") {
        common.compare(n);
    } else {
        // The default in FreeFileSync.
        common.job.behaviour.symlinks = SymlinkMode::Skip;
        common.warn("settings for the comparison are missing, defaults are used");
    }
    if child(root, "Filter").is_none() {
        common.warn("filter is missing, nothing is excluded");
    }

    let pairs: Vec<Node> = child(root, "FolderPairs")
        .into_iter()
        .flat_map(|n| elements(n).filter(|p| p.tag_name().name() == "Pair"))
        // FreeFileSync ignores empty pairs, too.
        .filter(|p| !text_of(*p, "Left").is_empty() || !text_of(*p, "Right").is_empty())
        .collect();
    if pairs.is_empty() {
        return Err(ImportError::NotAJob("it contains no folder pair".into()));
    }
    let several = pairs.len() > 1;
    Ok(pairs
        .into_iter()
        .enumerate()
        .map(|(i, pair)| {
            let mut d = common.clone();
            if several {
                d.job.name = format!("{name} {}", i + 1);
            }
            // Settings of the pair replace the common ones, except for filters.
            if let Some(n) = child(pair, "Compare") {
                d.compare(n);
            }
            match child(pair, "Synchronize").or(child(root, "Synchronize")) {
                Some(n) => d.synchronize(n, env),
                None => {
                    d.job.delete.mode = DeleteMode::Never;
                    d.disable("settings for the synchronization are missing");
                }
            }
            d.filters(child(root, "Filter"), child(pair, "Filter"));
            d.job.source = d.folder(&text_of(pair, "Left"), "source", env);
            d.job.target = d.folder(&text_of(pair, "Right"), "target", env);
            d.finish()
        })
        .collect())
}

fn elements<'a, 'i>(n: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(Node::is_element)
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    elements(n).find(|c| c.tag_name().name() == name)
}

fn text(n: Node) -> String {
    n.descendants()
        .filter_map(|c| c.is_text().then(|| c.text()).flatten())
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Text of a child element, empty if there is none.
fn text_of(n: Node, name: &str) -> String {
    child(n, name).map(text).unwrap_or_default()
}

/// Known child elements and attributes of an element. `None` = not descended into.
fn schema(element: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match element {
        "FreeFileSync" => (
            &[
                "Notes",
                "Compare",
                "Synchronize",
                "Filter",
                "FolderPairs",
                "Errors",
                "PostSyncCommand",
                "LogFolder",
                "EmailNotification",
                "GridViewType",
                "Batch",
                "Performance",
            ],
            &["XmlType", "XmlFormat"],
        ),
        "Compare" => (&["Variant", "Symlinks", "IgnoreTimeShift"], &[]),
        "Synchronize" => (
            &[
                "Variant",
                "Differences",
                "Changes",
                "DetectMovedFiles",
                "DeletionPolicy",
                "VersioningFolder",
            ],
            &[],
        ),
        "Differences" => (&[], &["LeftOnly", "LeftNewer", "RightNewer", "RightOnly"]),
        "VersioningFolder" => (&[], &["Style", "MaxAge", "MinCount", "MaxCount"]),
        "Filter" => (
            &["Include", "Exclude", "SizeMin", "SizeMax", "TimeSpan"],
            &[],
        ),
        "Include" | "Exclude" => (&["Item"], &[]),
        "SizeMin" | "SizeMax" => (&[], &["Unit"]),
        "TimeSpan" => (&[], &["Type"]),
        "FolderPairs" => (&["Pair"], &[]),
        "Pair" => (&["Left", "Right", "Compare", "Synchronize", "Filter"], &[]),
        "Left" | "Right" => (&[], &["Threads"]),
        "Errors" => (&[], &["Ignore", "Retry", "Delay"]),
        "PostSyncCommand" | "EmailNotification" => (&[], &["Condition"]),
        "Notes" | "LogFolder" | "GridViewType" | "Item" | "Variant" | "Symlinks"
        | "IgnoreTimeShift" | "DetectMovedFiles" | "DeletionPolicy" => (&[], &[]),
        _ => return None,
    })
}

/// A job under construction.
#[derive(Clone)]
struct Draft {
    job: Job,
    messages: Vec<Message>,
}

impl Draft {
    fn new(job: Job) -> Self {
        Self {
            job,
            messages: Vec::new(),
        }
    }

    fn add(&mut self, level: Level, text: String) {
        let m = Message { level, text };
        if !self.messages.contains(&m) {
            self.messages.push(m);
        }
    }

    fn warn(&mut self, text: impl Into<String>) {
        self.add(Level::Warning, text.into());
    }

    fn note(&mut self, text: impl Into<String>) {
        self.add(Level::Note, text.into());
    }

    fn disable(&mut self, why: impl std::fmt::Display) {
        self.job.enabled = false;
        self.warn(format!("job is disabled: {why}"));
    }

    /// Settings that apply to the whole file.
    fn general(&mut self, root: Node) {
        self.unknown(root);
        let format = root.attribute("XmlFormat").unwrap_or("?");
        if format != KNOWN_FORMAT {
            self.warn(format!(
                "file format {format} is not tested (only {KNOWN_FORMAT}), please check the job"
            ));
        }
        self.job.notes = text_of(root, "Notes");

        if let Some(e) = child(root, "Errors") {
            let number = |name| e.attribute(name).and_then(|v| v.trim().parse().ok());
            if let Some(n) = number("Retry") {
                self.job.behaviour.retry = n;
            }
            if let Some(n) = number("Delay") {
                self.job.behaviour.retry_delay_s = n;
            }
            if e.attribute("Ignore") == Some("false") {
                self.note(
                    "FreeFileSync asks when an error occurs; artsync skips the entry and reports it",
                );
            }
        }
        if let Some(c) = child(root, "PostSyncCommand") {
            let command = text(c);
            match c.attribute("Condition").unwrap_or("Completion") {
                _ if command.is_empty() => {}
                "Completion" => self.job.hooks.post.push(command),
                "Success" => self.job.hooks.post_success.push(command),
                "Errors" => self.job.hooks.post_error.push(command),
                other => self.warn(format!(
                    "command after synchronization was not taken over, because artsync has no condition {other:?}: {command}"
                )),
            }
        }
        if child(root, "GridViewType").is_some() {
            self.note("the view settings are not taken over");
        }
        if !text_of(root, "LogFolder").is_empty() {
            self.note("the log folder is not taken over, artsync has its own logs");
        }
        if !text_of(root, "EmailNotification").is_empty() {
            self.note("the e-mail notification is not taken over");
        }
        if child(root, "Batch").is_some() {
            self.note(
                "the batch settings (progress window, action after completion) are not taken over",
            );
        }
        if child(root, "Performance").is_some() {
            self.note("the performance settings are not taken over");
        }
        self.note(
            "FreeFileSync enters other filesystems mounted below the source, artsync does not (behaviour.one_filesystem)",
        );
        self.note(
            "artsync also mirrors permissions and directory times (metadata.mode, metadata.times), so the first plan may list many of them",
        );
        self.note(
            "FreeFileSync does not store the UUID of the target device; check that the target is mounted",
        );
    }

    fn unknown(&mut self, n: Node) {
        let name = n.tag_name().name();
        let Some((children, attributes)) = schema(name) else {
            return;
        };
        for a in n.attributes() {
            if !attributes.contains(&a.name()) {
                self.warn(format!(
                    "unknown setting <{name} {}={:?}> is ignored",
                    a.name(),
                    a.value()
                ));
            }
        }
        for c in elements(n) {
            let c_name = c.tag_name().name();
            if children.contains(&c_name) {
                self.unknown(c);
            } else {
                self.warn(format!("unknown setting <{name}><{c_name}> is ignored"));
            }
        }
    }

    fn compare(&mut self, n: Node) {
        self.job.compare.method = match text_of(n, "Variant").as_str() {
            "TimeAndSize" => CompareMethod::SizeMtime,
            "Size" => CompareMethod::SizeOnly,
            "Content" => {
                self.warn("comparison by content is not implemented in artsync yet, `plan` refuses this job");
                CompareMethod::Hash
            }
            other => {
                self.disable(format!("unknown comparison variant {other:?}"));
                CompareMethod::SizeMtime
            }
        };
        self.job.behaviour.symlinks = match text_of(n, "Symlinks").as_str() {
            "Exclude" | "" => SymlinkMode::Skip,
            "Direct" => SymlinkMode::CopyLink,
            "Follow" => SymlinkMode::Follow,
            other => {
                self.disable(format!("unknown handling of symlinks {other:?}"));
                SymlinkMode::Skip
            }
        };
        self.job.compare.ignore_time_shift_hours.clear();
        for item in text_of(n, "IgnoreTimeShift").split([',', ';', ' ']) {
            if item.is_empty() {
                continue;
            }
            let hours = item.trim_start_matches(['-', '+']);
            match hours.strip_suffix(":00").unwrap_or(hours).parse() {
                Ok(h) => self.job.compare.ignore_time_shift_hours.push(h),
                Err(_) => self.warn(format!(
                    "time shift {item:?} is not taken over, only whole hours are supported"
                )),
            }
        }
    }

    fn synchronize(&mut self, n: Node, env: &dyn Fn(&str) -> Option<String>) {
        match text_of(n, "DeletionPolicy").as_str() {
            "Permanent" => self.job.delete.mode = DeleteMode::Delete,
            "RecycleBin" => {
                self.job.delete.mode = DeleteMode::Delete;
                self.warn("FreeFileSync moves deleted and overwritten files to the recycle bin, artsync deletes them for good (alternative: delete.mode = \"versioned\" with version_overwritten)");
            }
            "Versioning" => self.versioning(n, env),
            other => {
                self.job.delete.mode = DeleteMode::Never;
                self.disable(format!("unknown handling of deletions {other:?}"));
            }
        }
        if text_of(n, "DetectMovedFiles") == "true" {
            self.note("artsync does not detect moved files, they are copied again");
        }

        let differences = child(n, "Differences");
        let direction = |name: &str| differences.and_then(|d| d.attribute(name)).unwrap_or("?");
        let names = ["LeftOnly", "LeftNewer", "RightNewer", "RightOnly"];
        let variant = text_of(n, "Variant");
        let is_mirror = if differences.is_some() {
            names.iter().all(|name| direction(name) == "right")
        } else {
            variant == "Mirror"
        };
        if !is_mirror {
            // Should the job be enabled by hand, it must not delete what FreeFileSync kept.
            if direction("RightOnly") != "right" {
                self.job.delete.mode = DeleteMode::Never;
            }
            let rules = if differences.is_some() {
                names.map(|n| format!("{n}={}", direction(n))).join(", ")
            } else if variant.is_empty() {
                "based on changes".into()
            } else {
                variant
            };
            self.disable(format!(
                "it is not a mirror from left to right ({rules}); artsync would always overwrite the target"
            ));
        }
    }

    fn versioning(&mut self, n: Node, env: &dyn Fn(&str) -> Option<String>) {
        /// Practically unlimited, but still usable for calculations with dates.
        const FOREVER_DAYS: u32 = 36_500;
        self.job.delete.mode = DeleteMode::Versioned;
        // In FreeFileSync, the setting covers overwritten files as well.
        self.job.delete.version_overwritten = true;
        let folder = child(n, "VersioningFolder");
        let path = folder.map(text).unwrap_or_default();
        if path.is_empty() {
            self.warn(format!(
                "no folder for old versions is set, {:?} in the target is used",
                self.job.delete.version_dir
            ));
        } else {
            self.job.delete.version_dir = self.folder(&path, "version folder", env);
        }
        let attribute = |name| folder.and_then(|f| f.attribute(name));
        self.job.delete.keep_days = match attribute("MaxAge").map(|v| v.trim().parse()) {
            Some(Ok(days)) if days > 0 => days,
            _ => FOREVER_DAYS,
        };
        if attribute("MinCount").is_some() || attribute("MaxCount").is_some() {
            self.job.delete.keep_days = FOREVER_DAYS;
            self.warn(
                "limits for the number of old versions are not supported, all versions are kept",
            );
        }
        self.note("artsync stores old versions in one folder per run, not with the naming scheme of FreeFileSync");
    }

    /// Combines the filter of the file with the one of the folder pair. In FreeFileSync,
    /// an entry has to pass both.
    fn filters(&mut self, global: Option<Node>, local: Option<Node>) {
        let mut include: Vec<String> = Vec::new();
        for n in [global, local].into_iter().flatten() {
            let items = |name| -> Vec<String> {
                child(n, name)
                    .into_iter()
                    .flat_map(elements)
                    .flat_map(|i| {
                        // `|` separates several patterns in one item.
                        text(i)
                            .split('|')
                            .map(|p| p.trim().to_owned())
                            .collect::<Vec<_>>()
                    })
                    .filter(|p| !p.is_empty())
                    .collect()
            };
            for p in items("Exclude") {
                if !self.job.filter.exclude.contains(&p) {
                    self.job.filter.exclude.push(p);
                }
            }
            let inc = items("Include");
            if !inc.is_empty() && !inc.iter().any(|p| p == "*") {
                if include.is_empty() {
                    include = inc;
                } else if include != inc {
                    self.disable(
                        "both the file and the folder pair restrict the included files, which artsync cannot combine; only the filter of the file was taken over",
                    );
                }
            }
            let min = self.size(n, "SizeMin");
            let max = self.size(n, "SizeMax");
            let f = &mut self.job.filter;
            f.size_min = f.size_min.max(min);
            f.size_max = match (f.size_max, max) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if let Some(t) = child(n, "TimeSpan") {
                let kind = t.attribute("Type").unwrap_or("None");
                if kind != "None" {
                    self.disable(format!(
                        "filtering by age is not supported ({kind}, {}), all files would be included",
                        text(t)
                    ));
                }
            }
        }
        if !include.is_empty() {
            self.job.filter.include = include;
        }
    }

    fn size(&mut self, filter: Node, name: &str) -> Option<u64> {
        let n = child(filter, name)?;
        let unit = n.attribute("Unit").unwrap_or("None");
        let factor = match unit {
            "None" => return None,
            "Byte" => 1,
            "KB" => 1024,
            "MB" => 1024 * 1024,
            _ => 0,
        };
        let bytes = text(n)
            .parse::<u64>()
            .ok()
            .filter(|_| factor > 0)
            .and_then(|v| v.checked_mul(factor));
        match bytes {
            Some(b) if factor > 1 => {
                self.warn(format!(
                    "size limit {name} {} {unit} was taken over as {b} bytes (1 KB = 1024 bytes), please check",
                    text(n)
                ));
            }
            Some(_) => {}
            None => self.disable(format!(
                "size limit {name} {:?} {unit} is not understood",
                text(n)
            )),
        }
        bytes
    }

    /// Resolves macros. A path that is not absolute afterwards is refused by `finish`.
    fn folder(&mut self, raw: &str, what: &str, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
        let mut path = String::new();
        let mut rest = raw;
        while let Some((before, after)) = rest.split_once('%') {
            path.push_str(before);
            // Without a second `%`, or with a `/` in between, it is a regular character.
            match after.split_once('%') {
                Some((name, tail)) if !name.is_empty() && !name.contains('/') => {
                    let value = env(name).or_else(|| {
                        name.eq_ignore_ascii_case("username")
                            .then(|| env("USER"))
                            .flatten()
                    });
                    if let Some(v) = value {
                        path.push_str(&v);
                        self.note(format!(
                            "%{name}% in the {what} was replaced with its current value {v:?}"
                        ));
                    } else {
                        path.push_str(&format!("%{name}%"));
                        self.disable(format!("%{name}% in the {what} is unknown"));
                    }
                    rest = tail;
                }
                _ => {
                    path.push('%');
                    rest = after;
                }
            }
        }
        path.push_str(rest);
        if let Some(tail) = path.strip_prefix("~/")
            && let Some(home) = env("HOME")
        {
            path = format!("{home}/{tail}");
        }
        let trimmed = path.trim_end_matches('/');
        PathBuf::from(if trimmed.is_empty() && !path.is_empty() {
            "/"
        } else {
            trimmed
        })
    }

    fn finish(self) -> Result<ConvertedJob, ImportError> {
        for (what, p) in [("source", &self.job.source), ("target", &self.job.target)] {
            if !p.is_absolute() {
                return Err(ImportError::Invalid(if p.as_os_str().is_empty() {
                    format!("the {what} folder is empty")
                } else {
                    format!(
                        "the {what} is not a local path starting with \"/\": {}",
                        p.display()
                    )
                }));
            }
        }
        let problems = self.job.validate();
        if !problems.is_empty() {
            return Err(ImportError::Invalid(problems.join("; ")));
        }
        Ok(ConvertedJob {
            job: self.job,
            messages: self.messages,
        })
    }
}
