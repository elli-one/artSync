//! Properties of the target filesystem that matter for the comparison and the plan.
//!
//! Everything is determined by reading only; nothing is created on the target.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What is known about the filesystem below the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetInfo {
    /// Type as listed in `/proc/self/mountinfo`, e.g. `ext4`; empty if unknown.
    pub fs_type: String,
    /// `Foto` and `foto` are the same name.
    pub case_insensitive: bool,
    /// Permissions and owner of the source can be stored.
    pub unix_permissions: bool,
    pub xattrs: bool,
    pub symlinks: bool,
    /// Characters that cannot be part of a name (besides `/` and NUL).
    pub forbidden_chars: &'static str,
    /// Trailing dots of a name are dropped by the filesystem.
    pub strips_trailing_dots: bool,
    pub max_file_size: Option<u64>,
    /// Allocation unit used for the space estimate.
    pub block_size: u64,
    /// Bytes available to the current user.
    pub available: u64,
    /// Total size of the filesystem.
    pub total: u64,
}

impl Default for TargetInfo {
    /// A Linux filesystem without restrictions and with unlimited space.
    fn default() -> Self {
        Self {
            fs_type: String::new(),
            case_insensitive: false,
            unix_permissions: true,
            xattrs: true,
            symlinks: true,
            forbidden_chars: "",
            strips_trailing_dots: false,
            max_file_size: None,
            block_size: 4096,
            available: u64::MAX,
            total: u64::MAX,
        }
    }
}

const WINDOWS_CHARS: &str = "\"*:<>?|\\";

impl TargetInfo {
    /// Examines the target. If it does not exist yet, its closest existing parent
    /// directory decides.
    pub fn detect(target: &Path) -> io::Result<Self> {
        let existing = closest_existing(target)?;
        let (fs_type, options) = fs::read("/proc/self/mountinfo")
            .ok()
            .and_then(|text| find_mount(&text, &existing))
            .unwrap_or_default();
        let mut info = Self::from_mount(&fs_type, &options);
        // Only the target itself is probed: a parent may be on another filesystem or
        // have other properties (case folding is a per-directory flag on ext4).
        if target.is_dir()
            && let Some(ci) = probe_case(target)
        {
            info.case_insensitive = ci;
        }
        let st = rustix::fs::statvfs(&existing)?;
        // Network filesystems report their transfer size here, not the allocation unit.
        let remote = ["nfs", "cifs", "smb", "fuse."]
            .iter()
            .any(|p| fs_type.starts_with(p));
        if !remote && st.f_frsize > 0 {
            info.block_size = st.f_frsize;
        }
        info.available = st.f_bavail.saturating_mul(st.f_frsize);
        info.total = st.f_blocks.saturating_mul(st.f_frsize);
        Ok(info)
    }

    /// Properties that follow from the filesystem type and the mount options.
    fn from_mount(fs_type: &str, options: &str) -> Self {
        let has = |name: &str| options.split(',').any(|o| o == name);
        let mut info = Self {
            fs_type: fs_type.to_owned(),
            ..Self::default()
        };
        match fs_type {
            "vfat" | "msdos" | "exfat" => {
                info.case_insensitive = true;
                info.unix_permissions = false;
                info.xattrs = false;
                info.symlinks = false;
                info.forbidden_chars = WINDOWS_CHARS;
                info.strips_trailing_dots = !has("keep_last_dots");
                if fs_type != "exfat" {
                    info.max_file_size = Some(u64::from(u32::MAX));
                }
            }
            "cifs" | "smb3" => {
                // With the POSIX/Unix extensions the server behaves like a Linux filesystem.
                if !has("posix") && !has("unix") {
                    info.case_insensitive = true;
                    info.unix_permissions = has("modefromsid");
                    // By default, the client maps the reserved characters to other ones.
                    info.forbidden_chars = if has("mapposix") || has("mapchars") {
                        "\\"
                    } else {
                        WINDOWS_CHARS
                    };
                }
            }
            // ntfs-3g; without the option `permissions` all files get the same mode.
            "fuseblk" => {
                info.unix_permissions = false;
                if has("windows_names") {
                    info.forbidden_chars = WINDOWS_CHARS;
                }
            }
            "ntfs" | "ntfs3" if has("windows_names") => info.forbidden_chars = WINDOWS_CHARS,
            _ => {}
        }
        info
    }

    /// Why an entry with this name cannot be created on the target, if so.
    pub fn name_problem(&self, name: &OsStr) -> Option<String> {
        let restricted = !self.forbidden_chars.is_empty();
        let bytes = name.as_bytes();
        if let Some(&b) = bytes
            .iter()
            .find(|b| self.forbidden_chars.as_bytes().contains(b) || (restricted && **b < 0x20))
        {
            return Some(format!(
                "{:?} is not allowed in names on {}",
                char::from(b),
                self.fs_type
            ));
        }
        (self.strips_trailing_dots && bytes.ends_with(b"."))
            .then(|| format!("names on {} cannot end with a dot", self.fs_type))
    }
}

fn closest_existing(path: &Path) -> io::Result<PathBuf> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for p in path.ancestors() {
        match fs::canonicalize(p) {
            Ok(p) => return Ok(p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Finds the mount containing `path` (absolute, without symlinks) and returns its
/// filesystem type and the options of the filesystem.
fn find_mount(mountinfo: &[u8], path: &Path) -> Option<(String, String)> {
    let mut best: Option<(usize, String, String)> = None;
    for line in mountinfo.split(|&b| b == b'\n') {
        // id parent major:minor root mount-point options [tags…] - type source super-options
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let Some(sep) = fields.iter().position(|f| *f == b"-") else {
            continue;
        };
        let (Some(mount), Some(fs_type), Some(opts)) =
            (fields.get(4), fields.get(sep + 1), fields.get(sep + 3))
        else {
            continue;
        };
        let mount = unescape(mount);
        let len = mount.len();
        // The last of several mounts on the same directory is the visible one.
        if path.starts_with(&mount) && best.as_ref().is_none_or(|(l, ..)| len >= *l) {
            best = Some((
                len,
                String::from_utf8_lossy(fs_type).into_owned(),
                String::from_utf8_lossy(opts).into_owned(),
            ));
        }
    }
    best.map(|(_, t, o)| (t, o))
}

/// Decodes the octal escapes (`\040` = space) used in `mountinfo`.
fn unescape(field: &[u8]) -> OsString {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = (field[i] == b'\\')
            .then(|| field.get(i + 1..i + 4))
            .flatten()
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        if let Some(b) = octal {
            out.push(b);
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    OsString::from_vec(out)
}

/// Number of directories searched for a name that contains letters.
const PROBE_DIRS: usize = 100;

/// Finds out whether names on the target are case-insensitive by looking up an existing
/// entry with upper and lower case swapped. `None` if there is no suitable entry.
fn probe_case(root: &Path) -> Option<bool> {
    let dev = fs::metadata(root).ok()?.dev();
    let mut dirs = vec![root.to_owned()];
    let mut next = 0;
    while next < dirs.len() && next < PROBE_DIRS {
        let dir = dirs[next].clone();
        next += 1;
        let Ok(list) = fs::read_dir(&dir) else {
            continue;
        };
        let entries: Vec<_> = list.filter_map(Result::ok).collect();
        let names: HashSet<OsString> = entries.iter().map(fs::DirEntry::file_name).collect();
        for name in &names {
            let Some(swapped) = swap_case(name) else {
                continue;
            };
            if names.contains(&swapped) {
                // Both spellings exist side by side.
                return Some(false);
            }
            match fs::symlink_metadata(dir.join(&swapped)) {
                Ok(_) => return Some(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(false),
                Err(_) => {}
            }
        }
        for e in &entries {
            if dirs.len() >= PROBE_DIRS {
                break;
            }
            // `DirEntry::metadata` does not follow symlinks.
            if e.metadata().is_ok_and(|m| m.is_dir() && m.dev() == dev) {
                dirs.push(e.path());
            }
        }
    }
    None
}

fn swap_case(name: &OsStr) -> Option<OsString> {
    let swapped: Vec<u8> = name
        .as_bytes()
        .iter()
        .map(|b| {
            if b.is_ascii_lowercase() {
                b.to_ascii_uppercase()
            } else {
                b.to_ascii_lowercase()
            }
        })
        .collect();
    (swapped != name.as_bytes()).then(|| OsString::from_vec(swapped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_is_found_by_longest_prefix() {
        let info = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
            30 22 8:17 / /media/usb\\040disk rw,relatime shared:5 - exfat /dev/sdb1 rw,uid=1000\n\
            31 22 8:33 / /media/usb rw - vfat /dev/sdc1 rw\n";
        let find = |p: &str| find_mount(info, Path::new(p)).unwrap().0;
        assert_eq!(find("/home/user"), "ext4");
        assert_eq!(find("/media/usb disk/backup"), "exfat");
        assert_eq!(find("/media/usb/backup"), "vfat");
        assert_eq!(find("/media/usb-other"), "ext4");
    }

    #[test]
    fn properties_from_mount() {
        let i = TargetInfo::from_mount("exfat", "rw");
        assert!(i.case_insensitive && !i.unix_permissions && !i.symlinks);
        assert!(i.name_problem(OsStr::new("a:b")).is_some());
        assert!(i.name_problem(OsStr::new("a.")).is_some());
        assert!(i.name_problem(OsStr::new("Größe.txt")).is_none());

        let i = TargetInfo::from_mount("cifs", "rw,nounix,mapposix");
        assert!(i.case_insensitive && !i.unix_permissions);
        assert!(i.name_problem(OsStr::new("a:b")).is_none());

        let i = TargetInfo::from_mount("smb3", "rw,posix");
        assert!(!i.case_insensitive && i.unix_permissions);

        let i = TargetInfo::from_mount("ext4", "rw");
        assert!(i.name_problem(OsStr::new("a:b?.")).is_none());
    }

    #[test]
    fn probing_case() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(probe_case(d.path()), None);
        fs::create_dir(d.path().join("123")).unwrap();
        assert_eq!(probe_case(d.path()), None);
        // Found in a subdirectory. The temporary directory is assumed to be on a
        // regular Linux filesystem.
        fs::write(d.path().join("123/Foto"), "").unwrap();
        assert_eq!(probe_case(d.path()), Some(false));
        fs::write(d.path().join("123/fOTO"), "").unwrap();
        assert_eq!(probe_case(d.path()), Some(false));
    }

    #[test]
    fn missing_target_uses_parent() {
        let d = tempfile::tempdir().unwrap();
        let a = TargetInfo::detect(d.path()).unwrap();
        let b = TargetInfo::detect(&d.path().join("x/y/z")).unwrap();
        assert_eq!((a.fs_type, a.total), (b.fs_type, b.total));
        assert!(a.block_size > 0);
    }
}
