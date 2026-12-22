//! Include/exclude filters in two syntaxes (see `doc/spec/09-freefilesync-import.md`).
//!
//! Common rules:
//! - Paths are relative to the job root, separated by `/`, without a leading `/`.
//! - An excluded directory is not entered (its contents are excluded as well).
//! - Includes apply to files: a file is included if the file itself or one of its
//!   parent directories matches an include pattern. Directories are always entered
//!   unless they are excluded.
//!
//! **glob** (default for new jobs):
//! - `*` and `?` stay within one path segment, `**` spans segments.
//! - Patterns without `/` are matched against the name (at any depth), like `.gitignore`.
//! - A pattern `x/**` also matches `x` itself.
//!
//! **ffs** (FreeFileSync, used by imported jobs):
//! - `*` also spans `/`, `?` matches exactly one character.
//! - `\` and `/` are equivalent; a leading separator is optional (always relative to the root).
//! - A pattern starting with `*/` additionally matches directly in the root
//!   (`*/.Trash-*/` matches `.Trash-1000` in the root and below).
//! - A trailing separator means "directories only".

use artsync_config::{FilterOptions, FilterSyntax};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

#[derive(Debug, thiserror::Error)]
pub enum FilterError {
    #[error("invalid pattern {pattern:?}: {message}")]
    Pattern { pattern: String, message: String },
}

/// Why a file is filtered out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRejection {
    /// Matches an exclude pattern.
    Pattern,
    /// Outside of the size limits.
    Size,
    /// Matches no include pattern.
    NotIncluded,
}

/// Compiled filter; thread-safe and cheap to evaluate.
#[derive(Debug, Clone)]
pub struct Filter {
    include: Matcher,
    exclude: Matcher,
    include_all: bool,
    size_min: Option<u64>,
    size_max: Option<u64>,
}

impl Filter {
    /// A filter that lets everything pass.
    pub fn all() -> Self {
        Self::new(&FilterOptions {
            include: vec!["*".into()],
            exclude: Vec::new(),
            ..FilterOptions::default()
        })
        .expect("default filter is valid")
    }

    pub fn new(opts: &FilterOptions) -> Result<Self, FilterError> {
        let ci = !opts.case_sensitive;
        let include_all = opts.include.is_empty()
            || opts
                .include
                .iter()
                .any(|p| matches!(p.trim(), "*" | "**" | "/*" | "\\*"));
        Ok(Self {
            include: Matcher::new(opts.syntax, &opts.include, ci)?,
            exclude: Matcher::new(opts.syntax, &opts.exclude, ci)?,
            include_all,
            size_min: opts.size_min,
            size_max: opts.size_max,
        })
    }

    /// Should this directory be entered and kept?
    pub fn dir_allowed(&self, rel: &str) -> bool {
        !self.exclude.is_match(rel, true)
    }

    /// Is this file (or symlink, or special file) included?
    /// Parent directories have already been checked with `dir_allowed` at this point.
    pub fn file_allowed(&self, rel: &str, size: Option<u64>) -> bool {
        self.check_file(rel, size).is_ok()
    }

    /// Like `file_allowed`, but tells why a file is rejected.
    pub fn check_file(&self, rel: &str, size: Option<u64>) -> Result<(), FileRejection> {
        if self.exclude.is_match(rel, false) {
            return Err(FileRejection::Pattern);
        }
        if size.is_some_and(|s| !self.size_allowed(s)) {
            return Err(FileRejection::Size);
        }
        if self.include_all
            || self.include.is_match(rel, false)
            || self.include.matches_ancestor(rel)
        {
            Ok(())
        } else {
            Err(FileRejection::NotIncluded)
        }
    }

    /// Does an exclude pattern match the entry or a directory above it?
    pub fn is_excluded(&self, rel: &str, is_dir: bool) -> bool {
        self.exclude.is_match(rel, is_dir) || self.exclude.matches_ancestor(rel)
    }

    /// Is a file of this size within the size limits?
    pub fn size_allowed(&self, size: u64) -> bool {
        self.size_min.is_none_or(|min| size >= min) && self.size_max.is_none_or(|max| size <= max)
    }
}

/// What an exclude pattern made for an entry is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// This entry, and for a directory everything in it.
    Entry,
    /// Everything with the same name, at any depth.
    Name,
    /// All names with the same extension.
    Extension,
}

/// An exclude pattern that matches the entry `rel`. In FFS syntax nothing can be escaped, so
/// special characters become `?`; the same applies to control characters.
pub fn exclude_pattern(
    syntax: FilterSyntax,
    rel: &str,
    is_dir: bool,
    rule: Rule,
) -> Option<String> {
    let name = rel.rsplit('/').next()?;
    let end = if is_dir { "/" } else { "" };
    let text = |s| literal(syntax, s);
    let pattern = match (rule, syntax) {
        // A glob without a separator would match at any depth.
        (Rule::Entry, FilterSyntax::Glob) if !rel.contains('/') => format!("{}/**", text(rel)),
        (Rule::Entry, _) => format!("{}{end}", text(rel)),
        (Rule::Name, FilterSyntax::Glob) => format!("{}{end}", text(name)),
        (Rule::Name, FilterSyntax::Ffs) => format!("*/{}{end}", text(name)),
        (Rule::Extension, _) => {
            let (stem, extension) = name.rsplit_once('.')?;
            if stem.is_empty() || extension.is_empty() {
                return None;
            }
            format!("*.{}", text(extension))
        }
    };
    Some(pattern)
}

fn literal(syntax: FilterSyntax, s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match (c, syntax) {
            // Patterns are edited and stored line by line.
            _ if c.is_control() => out.push('?'),
            ('*' | '?' | '\\', FilterSyntax::Ffs) => out.push('?'),
            ('*' | '?' | '[' | ']' | '{' | '}' | '\\', FilterSyntax::Glob) => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    // Spaces around a pattern are ignored.
    let space = |c: char| match syntax {
        FilterSyntax::Glob => format!("{{{c}}}"),
        FilterSyntax::Ffs => "?".to_owned(),
    };
    if let Some(c) = out.chars().next_back().filter(|c| c.is_whitespace()) {
        out.truncate(out.len() - c.len_utf8());
        out += &space(c);
    }
    if let Some(c) = out.chars().next().filter(|c| c.is_whitespace()) {
        out.replace_range(..c.len_utf8(), &space(c));
    }
    out
}

#[derive(Debug, Clone)]
enum Matcher {
    Glob(GlobMatcher),
    Ffs(FfsMatcher),
}

impl Matcher {
    fn new(syntax: FilterSyntax, patterns: &[String], ci: bool) -> Result<Self, FilterError> {
        Ok(match syntax {
            FilterSyntax::Glob => Self::Glob(GlobMatcher::new(patterns, ci)?),
            FilterSyntax::Ffs => Self::Ffs(FfsMatcher::new(patterns, ci)),
        })
    }

    fn is_match(&self, rel: &str, is_dir: bool) -> bool {
        match self {
            Self::Glob(m) => m.is_match(rel, is_dir),
            Self::Ffs(m) => m.is_match(rel, is_dir),
        }
    }

    fn matches_ancestor(&self, rel: &str) -> bool {
        let mut end = rel.len();
        while let Some(pos) = rel[..end].rfind('/') {
            if self.is_match(&rel[..pos], true) {
                return true;
            }
            end = pos;
        }
        false
    }
}

// ---------------------------------------------------------------- glob

#[derive(Debug, Clone)]
struct GlobMatcher {
    /// Patterns containing `/`: matched against the whole relative path.
    path: GlobSet,
    path_dir_only: GlobSet,
    /// Patterns without `/`: matched against the name.
    name: GlobSet,
    name_dir_only: GlobSet,
}

impl GlobMatcher {
    fn new(patterns: &[String], ci: bool) -> Result<Self, FilterError> {
        let mut path = GlobSetBuilder::new();
        let mut path_dir = GlobSetBuilder::new();
        let mut name = GlobSetBuilder::new();
        let mut name_dir = GlobSetBuilder::new();
        for raw in patterns {
            let mut p = raw.trim().trim_start_matches('/');
            if p.is_empty() {
                continue;
            }
            let dir_only = p.ends_with('/') && p.len() > 1;
            p = p.trim_end_matches('/');
            let mut variants = vec![p.to_owned()];
            if let Some(base) = p.strip_suffix("/**")
                && !base.is_empty()
            {
                variants.push(base.to_owned());
            }
            let (target_any, target_dir) = if p.contains('/') {
                (&mut path, &mut path_dir)
            } else {
                (&mut name, &mut name_dir)
            };
            for v in variants {
                let glob = GlobBuilder::new(&v)
                    .case_insensitive(ci)
                    .literal_separator(true)
                    .backslash_escape(true)
                    .build()
                    .map_err(|e| FilterError::Pattern {
                        pattern: raw.clone(),
                        message: e.kind().to_string(),
                    })?;
                if dir_only {
                    target_dir.add(glob);
                } else {
                    target_any.add(glob);
                }
            }
        }
        let build = |b: GlobSetBuilder| b.build().expect("globs were validated individually");
        Ok(Self {
            path: build(path),
            path_dir_only: build(path_dir),
            name: build(name),
            name_dir_only: build(name_dir),
        })
    }

    fn is_match(&self, rel: &str, is_dir: bool) -> bool {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        self.path.is_match(rel)
            || self.name.is_match(name)
            || (is_dir && (self.path_dir_only.is_match(rel) || self.name_dir_only.is_match(name)))
    }
}

// ---------------------------------------------------------------- ffs

#[derive(Debug, Clone)]
struct FfsMatcher {
    masks: Vec<FfsMask>,
    ci: bool,
}

#[derive(Debug, Clone)]
struct FfsMask {
    chars: Vec<char>,
    dir_only: bool,
}

impl FfsMatcher {
    fn new(patterns: &[String], ci: bool) -> Self {
        let mut masks = Vec::new();
        for raw in patterns {
            let mut p: String = raw.trim().replace('\\', "/");
            while p.starts_with('/') {
                p.remove(0);
            }
            if p.is_empty() {
                continue;
            }
            let dir_only = p.ends_with('/');
            let p = p.trim_end_matches('/');
            if p.is_empty() {
                continue;
            }
            let norm = |s: &str| -> Vec<char> { if ci { fold(s) } else { s.chars().collect() } };
            masks.push(FfsMask {
                chars: norm(p),
                dir_only,
            });
            if let Some(rest) = p.strip_prefix("*/")
                && !rest.is_empty()
            {
                masks.push(FfsMask {
                    chars: norm(rest),
                    dir_only,
                });
            }
        }
        Self { masks, ci }
    }

    fn is_match(&self, rel: &str, is_dir: bool) -> bool {
        if self.masks.is_empty() {
            return false;
        }
        let text: Vec<char> = if self.ci {
            fold(rel)
        } else {
            rel.chars().collect()
        };
        self.masks
            .iter()
            .any(|m| (is_dir || !m.dir_only) && wildcard(&m.chars, &text))
    }
}

fn fold(s: &str) -> Vec<char> {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// `*` = any number of characters (including `/`), `?` = exactly one character.
fn wildcard(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffs(exclude: &[&str]) -> Filter {
        Filter::new(&FilterOptions {
            syntax: FilterSyntax::Ffs,
            include: vec!["*".into()],
            exclude: exclude.iter().map(|s| s.to_string()).collect(),
            ..FilterOptions::default()
        })
        .unwrap()
    }

    fn glob(include: &[&str], exclude: &[&str]) -> Filter {
        Filter::new(&FilterOptions {
            syntax: FilterSyntax::Glob,
            include: include.iter().map(|s| s.to_string()).collect(),
            exclude: exclude.iter().map(|s| s.to_string()).collect(),
            ..FilterOptions::default()
        })
        .unwrap()
    }

    #[test]
    fn patterns_made_for_entries() {
        let names = [
            "a",
            "a.txt",
            "ä ö",
            " a ",
            " ",
            "a*b",
            "*",
            "**",
            "?",
            "a?",
            "[x]",
            "]",
            "{a,b}",
            "!a",
            "a\\b",
            "\\",
            "a\\",
            "a\nb",
            "\n",
            "\u{a0}x\u{a0}",
            "#a",
            "-",
            ".hidden",
            "a.b.c",
            "x.[y]",
            "x. ",
            "a.",
            "...",
        ];
        for syntax in [FilterSyntax::Glob, FilterSyntax::Ffs] {
            for (name, dir) in names.iter().flat_map(|n| [(n, true), (n, false)]) {
                for rel in [
                    (*name).to_owned(),
                    format!("s/{name}"),
                    format!("{name}/{name}"),
                ] {
                    let filter = |rule| {
                        let pattern = exclude_pattern(syntax, &rel, dir, rule)?;
                        assert!(!pattern.contains('\n'));
                        let mut o = FilterOptions {
                            syntax,
                            ..FilterOptions::default()
                        };
                        o.exclude = vec![pattern];
                        Some(Filter::new(&o).unwrap())
                    };
                    let f = filter(Rule::Entry).unwrap();
                    assert!(f.is_excluded(&rel, dir), "{syntax:?} {rel:?}");
                    assert!(f.is_excluded(&format!("{rel}/in"), false));
                    for other in [
                        format!("qqq/{rel}"),
                        format!("{rel}qq"),
                        format!("qq{rel}"),
                        "qqq/qqq".into(),
                    ] {
                        assert!(!f.is_excluded(&other, dir), "{syntax:?} {rel:?} {other:?}");
                    }
                    let f = filter(Rule::Name).unwrap();
                    for same in [rel.clone(), (*name).to_owned(), format!("q/r/{name}")] {
                        assert!(f.is_excluded(&same, dir), "{syntax:?} {rel:?} {same:?}");
                    }
                    assert!(
                        !f.is_excluded(&format!("qqq/{name}qqq"), dir),
                        "{syntax:?} {name:?}"
                    );
                    if let Some(f) = filter(Rule::Extension) {
                        assert!(f.is_excluded(&rel, dir), "{syntax:?} {rel:?}");
                        assert!(!f.is_excluded("q/qqqq", dir));
                    }
                }
            }
        }
        let make = |rel, rule| exclude_pattern(FilterSyntax::Glob, rel, false, rule);
        assert_eq!(make("a/b.tmp", Rule::Extension).unwrap(), "*.tmp");
        assert_eq!(make("a/.hidden", Rule::Extension), None);
    }

    #[test]
    fn wildcard_basics() {
        let w = |p: &str, t: &str| {
            wildcard(
                &p.chars().collect::<Vec<_>>(),
                &t.chars().collect::<Vec<_>>(),
            )
        };
        assert!(w("*", ""));
        assert!(w("*.obj", "a/b/c.obj"));
        assert!(w("a?c", "abc"));
        assert!(!w("a?c", "ac"));
        assert!(w("*/Release", "x/y/Release"));
        assert!(!w("*/Release", "Release"));
        assert!(w("**a", "bba"));
    }

    // Rules from spec 09, tested with real patterns from existing FFS jobs.
    #[test]
    fn ffs_rules_from_spec() {
        // Exclude list of a typical development job
        let f = ffs(&[
            "*/.Trash-*/",
            "*.obj",
            "*/Release",
            "#recycle",
            "*/node_modules",
            "*.so",
        ]);
        assert!(!f.file_allowed("src/main.obj", None), "*.obj in any depth");
        assert!(!f.file_allowed("main.obj", None), "*.obj in root");
        assert!(!f.dir_allowed("proj/Release"), "*/Release dir");
        assert!(
            !f.file_allowed("proj/Release", None),
            "*/Release also a file"
        );
        assert!(!f.dir_allowed("Release"), "*/ also matches in root");
        assert!(!f.dir_allowed("a/b/node_modules"));
        assert!(!f.dir_allowed("#recycle"), "#recycle in root");
        assert!(f.dir_allowed("sub/#recycle"), "#recycle only in root");
        assert!(!f.dir_allowed(".Trash-1000"), "trash in root");
        assert!(!f.dir_allowed("x/.Trash-1000"), "trash deeper");
        assert!(
            f.file_allowed(".Trash-1000", None),
            "trailing / = only directories"
        );
        assert!(
            f.file_allowed("libfoo.so.1", None),
            "*.so needs .so at the end"
        );
        assert!(f.file_allowed("src/main.rs", None));
    }

    #[test]
    fn ffs_case_and_separators() {
        let f = ffs(&["$RECYCLE.BIN", "\\Sub\\*.txt", "*/debug"]);
        assert!(!f.dir_allowed("$Recycle.Bin"), "case insensitive");
        assert!(
            !f.file_allowed("sub/a.TXT", None),
            "backslash = slash, case insensitive"
        );
        assert!(
            f.file_allowed("other/sub/a.txt", None),
            "leading separator = root"
        );
        assert!(!f.dir_allowed("target/Debug"));
    }

    #[test]
    fn ffs_case_sensitive_option() {
        let f = Filter::new(&FilterOptions {
            syntax: FilterSyntax::Ffs,
            exclude: vec!["*/Debug".into()],
            case_sensitive: true,
            ..FilterOptions::default()
        })
        .unwrap();
        assert!(f.dir_allowed("target/debug"));
        assert!(!f.dir_allowed("target/Debug"));
    }

    #[test]
    fn ffs_include_with_ancestor() {
        let f = Filter::new(&FilterOptions {
            syntax: FilterSyntax::Ffs,
            include: vec!["\\Photos\\".into()],
            ..FilterOptions::default()
        })
        .unwrap();
        assert!(
            f.file_allowed("Photos/2020/a.jpg", None),
            "included via parent folder"
        );
        assert!(!f.file_allowed("Music/a.mp3", None));
        assert!(f.dir_allowed("Music"), "directories are still entered");
    }

    #[test]
    fn glob_rules() {
        let f = glob(
            &["*"],
            &["**/.cache/**", "node_modules", "*.tmp", "target/"],
        );
        assert!(!f.dir_allowed("home/.cache"), "x/** also matches x");
        assert!(
            !f.dir_allowed("a/b/node_modules"),
            "name pattern in any depth"
        );
        assert!(!f.file_allowed("a/x.tmp", None));
        assert!(!f.dir_allowed("crate/target"));
        assert!(
            f.file_allowed("crate/target", None),
            "trailing / = only directories"
        );
        assert!(f.file_allowed("a/b.txt", None));
    }

    #[test]
    fn glob_star_stays_in_segment() {
        let f = glob(&["docs/*.md"], &[]);
        assert!(f.file_allowed("docs/a.md", None));
        assert!(!f.file_allowed("docs/sub/a.md", None));
    }

    #[test]
    fn size_limits() {
        let f = Filter::new(&FilterOptions {
            size_min: Some(10),
            size_max: Some(100),
            ..FilterOptions::default()
        })
        .unwrap();
        assert!(!f.file_allowed("a", Some(5)));
        assert!(f.file_allowed("a", Some(50)));
        assert!(!f.file_allowed("a", Some(500)));
    }

    #[test]
    fn bad_glob_is_reported() {
        let r = Filter::new(&FilterOptions {
            exclude: vec!["a[".into()],
            ..FilterOptions::default()
        });
        assert!(r.is_err());
    }
}
