//! Mounted filesystems: which one a path is on, whether a filesystem that belongs there
//! is missing, and how to recognize a device again.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use artsync_config::{Job, normalize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// `major:minor` of the filesystem.
    pub device_number: String,
    pub point: PathBuf,
    pub fs_type: String,
    /// Device or remote share, e.g. `/dev/sdb1` or `//server/share`.
    pub source: PathBuf,
    /// Options of the filesystem (not of the mount).
    pub options: String,
    /// Not a filesystem of its own, but a directory of the system disk that a sandbox
    /// makes accessible, e.g. `/media`.
    pub is_passed_on: bool,
}

/// The mounts of this process and the mount points configured in `/etc/fstab`.
#[derive(Debug, Clone, Default)]
pub struct Mounts {
    mounts: Vec<Mount>,
    configured: Vec<PathBuf>,
}

/// Directories meant for mounting other filesystems. What is stored here directly on the
/// system disk was most likely written while the real device was missing.
const MOUNT_AREAS: [&str; 3] = ["/mnt", "/media", "/run/media"];

impl Mounts {
    pub fn read() -> Self {
        let read = |p: &str| fs::read(p).unwrap_or_default();
        let mounts = read("/proc/self/mountinfo");
        if Path::new("/.flatpak-info").exists() {
            Self::parse_in_sandbox(&mounts, &read("/run/host/etc/fstab"))
        } else {
            Self::parse(&mounts, &read("/etc/fstab"))
        }
    }

    /// In a Flatpak, every directory in the root of the system is a mount, whether a device
    /// is mounted there or not.
    fn parse_in_sandbox(mountinfo: &[u8], fstab: &[u8]) -> Self {
        let mut out = Self::parse(mountinfo, fstab);
        let lines = mountinfo.split(|&b| b == b'\n');
        let roots = lines.filter(|l| parse_mount(l).is_some()).map(|l| {
            let root = l.split(|&b| b == b' ').nth(3).unwrap_or_default();
            PathBuf::from(unescape(root))
        });
        for (m, root) in out.mounts.iter_mut().zip(roots) {
            // Of a device, usually `/` is mounted. With btrfs, the system itself may be in a
            // subvolume: `/@/media`.
            let rel = m.point.strip_prefix("/").unwrap_or(&m.point);
            m.is_passed_on = !rel.as_os_str().is_empty() && root.ends_with(rel);
        }
        out
    }

    pub fn parse(mountinfo: &[u8], fstab: &[u8]) -> Self {
        Self {
            mounts: mountinfo
                .split(|&b| b == b'\n')
                .filter_map(parse_mount)
                .collect(),
            configured: fstab
                .split(|&b| b == b'\n')
                .filter_map(|line| {
                    let mut f = line
                        .split(|b| b.is_ascii_whitespace())
                        .filter(|f| !f.is_empty());
                    let device = f.next()?;
                    let point = PathBuf::from(unescape(f.next()?));
                    let relevant =
                        !device.starts_with(b"#") && point.is_absolute() && point != Path::new("/");
                    relevant.then_some(point)
                })
                .collect(),
        }
    }

    /// The mount containing `path` (absolute, without symlinks).
    pub fn containing(&self, path: &Path) -> Option<&Mount> {
        // The last of several mounts on the same directory is the visible one.
        self.mounts
            .iter()
            .filter(|m| path.starts_with(&m.point))
            .max_by_key(|m| m.point.components().count())
    }

    /// The directory a filesystem should be mounted on, but is not, if `path` belongs to
    /// such a filesystem. `path` must not contain symlinks, but need not exist.
    pub fn missing_mount(&self, path: &Path) -> Option<PathBuf> {
        let mount = self.containing(path)?;
        let is_below = |dir: &Path| mount.point.starts_with(dir) && !mount.is_passed_on;
        // The most specific mount point decides: `/mnt/a/b` may be mounted without `/mnt/a`.
        let configured = self
            .configured
            .iter()
            .filter(|c| path.starts_with(c))
            .max_by_key(|c| c.components().count());
        if let Some(c) = configured
            // An automount point that was accessed, but whose device did not appear.
            && (!is_below(c) || mount.fs_type == "autofs")
        {
            return Some(c.clone());
        }
        let area = MOUNT_AREAS
            .iter()
            .map(Path::new)
            .find(|a| path.starts_with(a) && !is_below(a))?;
        // The mount point itself is unknown here; name the directory below the area.
        let below = path.strip_prefix(area).ok()?.iter().next();
        Some(below.map_or(area.to_owned(), |name| area.join(name)))
    }

    /// Configured mount points below `path` that nothing is mounted on, relative to it.
    pub fn missing_below(&self, path: &Path) -> Vec<PathBuf> {
        self.configured
            .iter()
            .filter(|c| {
                !self
                    .mounts
                    .iter()
                    .any(|m| m.point == **c && !m.is_passed_on)
            })
            .filter_map(|c| c.strip_prefix(path).ok())
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(Path::to_owned)
            .collect()
    }

    /// The mounted filesystems that have a UUID, one per device: mount point, type and
    /// `uuid:<UUID>`.
    pub fn volumes(&self) -> Vec<(PathBuf, String, String)> {
        let mut out: Vec<(PathBuf, String, String)> = Vec::new();
        for m in self.mounts.iter().filter(|m| m.source.starts_with("/dev/")) {
            // Another mount may hide this one.
            if self.containing(&m.point) != Some(m) {
                continue;
            }
            if let Some(id) = self.device_id(&m.point)
                && id.starts_with("uuid:")
                && !out.iter().any(|(_, _, known)| *known == id)
            {
                out.push((m.point.clone(), m.fs_type.clone(), id));
            }
        }
        out
    }

    /// Identifies the filesystem `path` is on: `uuid:<UUID>` for local devices,
    /// `<type>:<source>` for others. `None` if there is nothing reliable.
    pub fn device_id(&self, path: &Path) -> Option<String> {
        let m = self.containing(path)?;
        if !m.source.starts_with("/dev/") {
            return Some(format!("{}:{}", m.fs_type, m.source.display()));
        }
        // Names such as `/dev/sdb1` depend on the order in which devices are connected.
        let device = fs::canonicalize(&m.source).ok()?;
        let uuid = if m.fs_type == "btrfs" {
            btrfs_uuid(&device)
        } else {
            None
        };
        uuid.or_else(|| uuid_of(&device))
            .map(|u| format!("uuid:{u}"))
    }
}

/// Why the target of a job is not connected, `None` if it is. Only looks at the list of
/// mounts: this neither wakes up a disk nor waits for a server.
pub fn target_problem(job: &Job, mounts: &Mounts) -> Option<String> {
    let target = normalize(&job.target);
    if let Some(p) = mounts.missing_mount(&target) {
        return Some(format!("nothing is mounted at {}", p.display()));
    }
    let expected = job.target_device.as_ref()?;
    let expected = format!("uuid:{}", expected.fs_uuid.trim());
    let found = mounts.device_id(&target);
    let is_right = found.is_some_and(|id| id.eq_ignore_ascii_case(&expected));
    (!is_right).then(|| "the target is on another device than the one given in the job".into())
}

fn uuid_of(device: &Path) -> Option<String> {
    fs::read_dir("/dev/disk/by-uuid")
        .ok()?
        .filter_map(Result::ok)
        .find(|e| fs::canonicalize(e.path()).is_ok_and(|d| d == device))
        .map(|e| e.file_name().to_string_lossy().into_owned())
}

/// A btrfs filesystem may consist of several devices, of which only one is listed in
/// `/dev/disk/by-uuid`.
fn btrfs_uuid(device: &Path) -> Option<String> {
    let name = device.file_name()?;
    fs::read_dir("/sys/fs/btrfs")
        .ok()?
        .filter_map(Result::ok)
        .find(|e| e.path().join("devices").join(name).exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
}

/// Resolves all symlinks in `path`, which must be absolute. In contrast to
/// `fs::canonicalize`, nothing has to exist: a link to a device that is not mounted leads
/// to the place where the device belongs, not to the directory containing the link.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    /// As in the kernel; more links are taken for a loop.
    const MAX_LINKS: u32 = 40;
    let mut out = PathBuf::from("/");
    let mut links = 0;
    // Components still to be processed, the next one last.
    let reversed = |p: &Path| -> Vec<OsString> {
        let names = p.components().map(|c| c.as_os_str().to_owned());
        names.rev().collect()
    };
    let mut todo = reversed(path);
    while let Some(name) = todo.pop() {
        if name == ".." {
            out.pop();
            continue;
        }
        if name == "." {
            continue;
        }
        // An absolute path starts with `/`, which replaces everything before it.
        out.push(&name);
        match fs::read_link(&out) {
            Ok(target) => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(rustix::io::Errno::LOOP.into());
                }
                out.pop();
                todo.extend(reversed(&target));
            }
            // Not a link, or it does not exist.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn parse_mount(line: &[u8]) -> Option<Mount> {
    // id parent major:minor root mount-point options [tags…] - type source super-options
    let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
    let sep = fields.iter().position(|f| *f == b"-")?;
    let text = |i: usize| Some(String::from_utf8_lossy(fields.get(i)?).into_owned());
    Some(Mount {
        device_number: text(2)?,
        point: unescape(fields.get(4)?).into(),
        fs_type: text(sep + 1)?,
        source: unescape(fields.get(sep + 2)?).into(),
        options: text(sep + 3)?,
        is_passed_on: false,
    })
}

/// Decodes the octal escapes (`\040` = space) used in `mountinfo` and `fstab`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_a_sandbox() {
        for system in ["", "/@"] {
            let info = format!(
                "1 0 0:120 /newroot / rw - tmpfs tmpfs rw\n\
                 2 1 259:1 {system}/home /home rw - ext4 /dev/nvme0n1p1 rw\n\
                 3 1 259:1 {system}/media /media rw - ext4 /dev/nvme0n1p1 rw\n\
                 4 3 8:1 / /media/u/usb rw - ext4 /dev/sda1 rw\n\
                 5 1 259:1 {system}/data /data rw - ext4 /dev/nvme0n1p1 rw\n\
                 6 1 8:2 / /big rw - ext4 /dev/sda2 rw\n"
            );
            let fstab = b"UUID=1 /data ext4 defaults 0 0\nUUID=2 /big ext4 defaults 0 0\n";
            let m = Mounts::parse_in_sandbox(info.as_bytes(), fstab);
            let missing = |p: &str| m.missing_mount(Path::new(p));
            assert_eq!(missing("/media/u/usb/backup"), None);
            assert_eq!(missing("/media/u/other/x"), Some("/media/u".into()));
            assert_eq!(missing("/data/x"), Some("/data".into()));
            assert_eq!(missing("/big/x"), None);
            assert_eq!(missing("/home/u"), None);
            assert_eq!(m.missing_below(Path::new("/")), [Path::new("data")]);
            // Without looking for this, everything would seem to be mounted.
            let naive = Mounts::parse(info.as_bytes(), fstab);
            assert_eq!(naive.missing_mount(Path::new("/media/u/other/x")), None);
        }
    }

    const INFO: &[u8] = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
        23 22 0:5 / /run rw - tmpfs tmpfs rw\n\
        30 22 8:17 / /media/usb\\040disk rw,relatime shared:5 - exfat /dev/sdb1 rw,uid=1000\n\
        31 22 8:33 / /media/usb rw - vfat /dev/sdc1 rw\n\
        32 22 0:9 / /mnt/nas/data rw - cifs //server/my\\040data rw\n\
        33 22 0:8 / /auto rw - autofs systemd-1 rw\n";
    const FSTAB: &[u8] = b"# /dev/x /commented ext4\n\
        UUID=1 / ext4 defaults 0 1\n\
        none none swap sw 0 0\n\
        UUID=2\t/srv/my\\040backup  auto noauto 0 0\n\
        UUID=3 /auto ext4 x-systemd.automount 0 0\n";

    #[test]
    fn mount_is_found_by_longest_prefix() {
        let m = Mounts::parse(INFO, b"");
        let find = |p: &str| m.containing(Path::new(p)).unwrap().fs_type.as_str();
        assert_eq!(find("/home/user"), "ext4");
        assert_eq!(find("/media/usb disk/backup"), "exfat");
        assert_eq!(find("/media/usb/backup"), "vfat");
        assert_eq!(find("/media/usb-other"), "ext4");
        assert_eq!(
            m.device_id(Path::new("/mnt/nas/data/x")).unwrap(),
            "cifs://server/my data"
        );
    }

    #[test]
    fn missing_mounts() {
        let m = Mounts::parse(INFO, FSTAB);
        let missing = |p: &str| {
            m.missing_mount(Path::new(p))
                .map(|p| p.to_str().unwrap().to_owned())
        };
        assert_eq!(missing("/home/user"), None);
        assert_eq!(missing("/media/usb/backup"), None);
        assert_eq!(missing("/mnt/nas/data/x"), None);
        assert_eq!(missing("/mnt/nas/other").unwrap(), "/mnt/nas");
        assert_eq!(missing("/media/user/disk/x").unwrap(), "/media/user");
        // `/run` is mounted, but that is not what belongs there.
        assert_eq!(missing("/run/media/user/disk").unwrap(), "/run/media/user");
        assert_eq!(missing("/srv/my backup/x").unwrap(), "/srv/my backup");
        assert_eq!(missing("/srv/other"), None);
        assert_eq!(missing("/commented/x"), None);
        assert_eq!(missing("/auto/x").unwrap(), "/auto");
        assert_eq!(
            m.missing_below(Path::new("/srv")),
            [PathBuf::from("my backup")]
        );
    }

    #[test]
    fn resolving_paths_that_do_not_exist() {
        let d = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(d.path()).unwrap();
        fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();
        assert_eq!(
            resolve(&root.join("link/a/b")).unwrap(),
            root.join("real/a/b")
        );
        assert_eq!(resolve(&root.join("link")).unwrap(), root.join("real"));
    }

    #[test]
    fn resolving_dead_links() {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(d.path()).unwrap();
        fs::create_dir_all(root.join("a/b")).unwrap();
        // Absolute, chained and relative links, and one in the middle of a target.
        symlink("/media/user/disk", root.join("abs")).unwrap();
        symlink("abs/sub", root.join("chain")).unwrap();
        symlink("../../gone/./x", root.join("a/b/rel")).unwrap();
        for (path, expected) in [
            ("abs/x", PathBuf::from("/media/user/disk/x")),
            ("abs", PathBuf::from("/media/user/disk")),
            ("chain/x", PathBuf::from("/media/user/disk/sub/x")),
            ("a/b/rel/y", root.join("gone/x/y")),
            ("a/b/../../abs/..", PathBuf::from("/media/user")),
        ] {
            assert_eq!(resolve(&root.join(path)).unwrap(), expected, "{path}");
        }
        symlink("loop2", root.join("loop1")).unwrap();
        symlink("loop1/x", root.join("loop2")).unwrap();
        let e = resolve(&root.join("loop1/y")).unwrap_err();
        assert_eq!(
            e.raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );
    }
}
