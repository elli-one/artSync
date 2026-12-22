//! What kind of storage a path is on, and how many threads should scan it.
//!
//! Many threads make a scan of an SSD faster. A hard disk has to move its heads for every
//! one of them, so it becomes slower, for all other programs, too.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::num::NonZero;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use artsync_config::SlowTarget;
use serde::{Deserialize, Serialize};

use crate::mounts::{Mount, Mounts, resolve};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    /// SSD, NVMe or memory.
    Fast,
    /// A hard disk, or something that contains one.
    Rotating,
    /// SMB, NFS etc.
    Network,
    /// E.g. FUSE filesystems without a device.
    Unknown,
}

/// More requests at the same time slowed down a NAS (see the measurements in
/// `doc/spec/07-roadmap.md`).
const NETWORK_THREADS: usize = 32;

/// Neither terrible for a hard disk nor for an SSD.
const UNKNOWN_THREADS: usize = 4;

impl StorageKind {
    /// `None` = the threads shared by all scans, one per CPU.
    fn threads(self) -> Option<usize> {
        match self {
            Self::Fast => None,
            Self::Rotating => Some(1),
            Self::Network => Some(cpus().min(NETWORK_THREADS)),
            Self::Unknown => Some(cpus().min(UNKNOWN_THREADS)),
        }
    }
}

impl std::fmt::Display for StorageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Fast => "SSD or memory",
            Self::Rotating => "hard disk",
            Self::Network => "network",
            Self::Unknown => "unknown device",
        })
    }
}

fn cpus() -> usize {
    std::thread::available_parallelism().map_or(1, NonZero::get)
}

/// How a directory is scanned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanThreads {
    pub storage: StorageKind,
    pub threads: usize,
    /// Specified by the user instead of derived from the storage.
    pub specified: bool,
    #[serde(skip)]
    disks: BTreeSet<PathBuf>,
}

impl ScanThreads {
    /// For the existing directory `path` (absolute, without symlinks). `specified` has
    /// precedence over the number that suits the storage.
    pub fn choose(path: &Path, mounts: &Mounts, specified: Option<usize>) -> Self {
        Self::new(System::new(Path::new("/")).storage(path, mounts), specified)
    }

    fn new(storage: Storage, specified: Option<usize>) -> Self {
        Self {
            storage: storage.kind,
            threads: specified
                .map(|n| n.max(1))
                .or(storage.kind.threads())
                .unwrap_or_else(rayon::current_num_threads),
            specified: specified.is_some(),
            disks: storage.disks,
        }
    }

    /// For [`crate::ScanOptions::threads`].
    pub fn option(&self) -> Option<usize> {
        (self.specified || self.storage != StorageKind::Fast).then_some(self.threads)
    }

    /// Both are on the same hard disk, so scanning them at the same time is slower than one
    /// after the other.
    pub fn compete(&self, other: &Self) -> bool {
        self.storage == StorageKind::Rotating
            && other.storage == StorageKind::Rotating
            && !self.disks.is_disjoint(&other.disks)
    }
}

impl std::fmt::Display for ScanThreads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = if self.threads == 1 { "" } else { "s" };
        let why = if self.specified { ", specified" } else { "" };
        write!(f, "{} thread{s} ({}{why})", self.threads, self.storage)
    }
}

/// How source and target of a job were scanned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanSetup {
    pub source: ScanThreads,
    pub target: ScanThreads,
    /// First the source, then the target, because they share a hard disk.
    pub one_after_the_other: bool,
}

impl std::fmt::Display for ScanSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "source: {}, target: {}", self.source, self.target)?;
        if self.one_after_the_other {
            f.write_str(", one after the other (same disk)")?;
        }
        Ok(())
    }
}

/// How the target is written to (`behaviour.slow_target`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteMode {
    /// Never `Auto`.
    pub mode: SlowTarget,
    /// Chosen by `auto`, so the behaviour of the disk may still change it.
    pub automatic: bool,
    pub why: String,
}

const SMR_MODELS: &str = include_str!("smr-models.txt");

impl WriteMode {
    pub fn choose(setting: SlowTarget, target: &Path, mounts: &Mounts) -> Self {
        System::new(Path::new("/")).write_mode(setting, target, mounts)
    }

    pub(crate) fn specified(mode: SlowTarget) -> Self {
        Self {
            mode,
            automatic: false,
            why: "specified".into(),
        }
    }
}

/// What jobs with this target share: its physical disks, or the server. Empty if unknown.
pub fn shared_devices(target: &Path, mounts: &Mounts) -> BTreeSet<String> {
    let Ok(target) = resolve(target) else {
        return BTreeSet::new();
    };
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let disks = System::new(Path::new("/")).storage(&target, mounts).disks;
    if !disks.is_empty() {
        return disks.iter().map(|d| text(d)).collect();
    }
    let Some(m) = mounts.containing(&target) else {
        return BTreeSet::new();
    };
    // `//server/share` or `server:/directory`
    let source = text(&m.source);
    let name = match source.strip_prefix("//") {
        Some(rest) => rest.split('/').next().unwrap_or(rest),
        None if source.contains(":/") => source.split(":/").next().unwrap_or(&source),
        None => return BTreeSet::from([format!("{} {}", m.fs_type, m.device_number)]),
    };
    BTreeSet::from([format!("server {}", name.to_lowercase())])
}

impl std::fmt::Display for WriteMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mode = match self.mode {
            SlowTarget::Bounded => "bounded",
            SlowTarget::Smr => "smr",
            SlowTarget::Off | SlowTarget::Auto => "normal",
        };
        write!(f, "{mode} ({})", self.why)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Storage {
    kind: StorageKind,
    /// The physical disks, as directories in `/sys`.
    disks: BTreeSet<PathBuf>,
}

/// The places where Linux describes its devices; tests use copies in another directory.
struct System {
    sys: PathBuf,
    udev: PathBuf,
}

/// Device mapper, RAID and loop devices on top of each other; more is taken for a loop.
const MAX_LAYERS: u32 = 16;

impl System {
    fn new(root: &Path) -> Self {
        Self {
            sys: root.join("sys"),
            udev: root.join("run/udev/data"),
        }
    }

    fn write_mode(&self, setting: SlowTarget, target: &Path, mounts: &Mounts) -> WriteMode {
        if setting != SlowTarget::Auto {
            return WriteMode::specified(setting);
        }
        let s = self.storage(target, mounts);
        let model = s.disks.iter().find_map(|d| {
            let m = self.property(d, "ID_MODEL")?.replace('_', " ");
            SMR_MODELS
                .lines()
                .any(|l| !l.trim().is_empty() && !l.starts_with('#') && m.starts_with(l.trim()))
                .then_some(m)
        });
        let is_usb = |d: &PathBuf| {
            d.strip_prefix(&self.sys)
                .is_ok_and(|p| p.iter().any(|c| c.to_string_lossy().starts_with("usb")))
        };
        let (mode, why) = if let Some(m) = model {
            (SlowTarget::Smr, format!("auto: known SMR disk {m}"))
        } else if s.kind == StorageKind::Rotating && s.disks.iter().any(is_usb) {
            (SlowTarget::Bounded, "auto: USB hard disk".into())
        } else {
            (SlowTarget::Off, format!("auto: {}", s.kind))
        };
        WriteMode {
            mode,
            automatic: true,
            why,
        }
    }

    fn storage(&self, path: &Path, mounts: &Mounts) -> Storage {
        let mut disks = BTreeSet::new();
        let kind = self.of_path(path, mounts, &mut disks, 0);
        Storage { kind, disks }
    }

    fn of_path(
        &self,
        path: &Path,
        mounts: &Mounts,
        disks: &mut BTreeSet<PathBuf>,
        depth: u32,
    ) -> StorageKind {
        let Some(m) = mounts.containing(path) else {
            return StorageKind::Unknown;
        };
        match m.fs_type.as_str() {
            "tmpfs" | "ramfs" => return StorageKind::Fast,
            "cifs" | "smb3" | "nfs" | "nfs4" | "ceph" | "afs" => return StorageKind::Network,
            _ => {}
        }
        let devices = self.devices_of(m);
        let kinds = devices
            .iter()
            .map(|d| self.of_device(d, mounts, disks, depth));
        combine(kinds)
    }

    /// The names of the block devices of a filesystem, e.g. `sda1` or `dm-0`.
    fn devices_of(&self, m: &Mount) -> Vec<OsString> {
        // btrfs has a device number of its own; with FUSE (ntfs-3g), it is the real one.
        let by_number = fs::canonicalize(self.sys.join("dev/block").join(&m.device_number))
            .ok()
            .and_then(|p| p.file_name().map(OsStr::to_owned));
        let Some(name) = by_number.or_else(|| self.name_of(&m.source)) else {
            return Vec::new();
        };
        if m.fs_type == "btrfs" {
            let all = entries(&self.sys.join("fs/btrfs"))
                .map(|f| f.join("devices"))
                .find(|d| d.join(&name).symlink_metadata().is_ok());
            if let Some(dir) = all {
                return entries(&dir)
                    .filter_map(|p| p.file_name().map(OsStr::to_owned))
                    .collect();
            }
        }
        vec![name]
    }

    fn name_of(&self, device: &Path) -> Option<OsString> {
        let name = device.strip_prefix("/dev").ok()?.file_name()?;
        if let Some(mapped) = device.strip_prefix("/dev/mapper").ok()
            && let Some(dm) = entries(&self.sys.join("class/block"))
                .find(|d| read(&d.join("dm/name")).is_some_and(|n| *n == *mapped.as_os_str()))
        {
            return dm.file_name().map(OsStr::to_owned);
        }
        // E.g. `/dev/disk/by-uuid/…`
        let real = fs::canonicalize(device).ok();
        let real = real.as_deref().and_then(Path::file_name);
        Some(real.unwrap_or(name).to_owned())
    }

    fn of_device(
        &self,
        name: &OsStr,
        mounts: &Mounts,
        disks: &mut BTreeSet<PathBuf>,
        depth: u32,
    ) -> StorageKind {
        let Ok(mut dir) = fs::canonicalize(self.sys.join("class/block").join(name)) else {
            return StorageKind::Unknown;
        };
        if depth > MAX_LAYERS {
            return StorageKind::Unknown;
        }
        // The directory of a partition is in the one of the disk.
        if dir.join("partition").exists() {
            dir.pop();
        }
        // LUKS, VeraCrypt, LVM, RAID: what they consist of.
        let below: Vec<_> = entries(&dir.join("slaves")).collect();
        if !below.is_empty() {
            let kinds = below.iter().filter_map(|p| p.file_name());
            return combine(kinds.map(|n| self.of_device(n, mounts, disks, depth + 1)));
        }
        if let Some(file) = read(&dir.join("loop/backing_file")) {
            return self.of_path(Path::new(&file), mounts, disks, depth + 1);
        }
        let kind = match (
            self.rotation_rate(&dir),
            read(&dir.join("queue/rotational")),
        ) {
            (Some(0), _) => StorageKind::Fast,
            (Some(_), _) => StorageKind::Rotating,
            (None, Some(r)) if r == "1" => StorageKind::Rotating,
            (None, Some(r)) if r == "0" => StorageKind::Fast,
            _ => StorageKind::Unknown,
        };
        disks.insert(dir);
        kind
    }

    /// The rotation rate the disk itself reports, 0 for an SSD. Many USB adapters do not
    /// tell the kernel that they contain an SSD, but udev asks the disk.
    fn rotation_rate(&self, disk: &Path) -> Option<u32> {
        self.property(disk, "ID_ATA_ROTATION_RATE_RPM")?
            .parse()
            .ok()
    }

    /// What udev knows about a disk.
    fn property(&self, disk: &Path, name: &str) -> Option<String> {
        let number = read(&disk.join("dev"))?.into_string().ok()?;
        let data = fs::read(self.udev.join(format!("b{number}"))).ok()?;
        String::from_utf8_lossy(&data)
            .lines()
            .find_map(|l| l.strip_prefix("E:")?.strip_prefix(name)?.strip_prefix('='))
            .map(str::to_owned)
    }
}

/// The slowest part decides.
fn combine(kinds: impl Iterator<Item = StorageKind>) -> StorageKind {
    let rank = |k: &StorageKind| match k {
        StorageKind::Fast => 0,
        StorageKind::Unknown => 1,
        StorageKind::Network => 2,
        StorageKind::Rotating => 3,
    };
    kinds.max_by_key(rank).unwrap_or(StorageKind::Unknown)
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
}

/// The content of a file in `/sys` without the line break at the end.
fn read(file: &Path) -> Option<OsString> {
    let mut text = fs::read(file).ok()?;
    if text.last() == Some(&b'\n') {
        text.pop();
    }
    Some(OsString::from_vec(text))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;

    /// A copy of the parts of `/sys` and `/run/udev` that are used.
    struct Fake(TempDir);

    impl Fake {
        fn new() -> Self {
            let f = Self(tempfile::tempdir().unwrap());
            for d in ["sys/class/block", "sys/dev/block", "run/udev/data"] {
                fs::create_dir_all(f.0.path().join(d)).unwrap();
            }
            f
        }

        fn write(&self, path: &str, text: &str) {
            let p = self.0.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, format!("{text}\n")).unwrap();
        }

        /// `path` is relative to `/sys/devices`.
        fn device(&self, path: &str, number: &str) {
            self.write(&format!("sys/devices/{path}/dev"), number);
            let real = self.0.path().join("sys/devices").join(path);
            let name = real.file_name().unwrap();
            let sys = self.0.path().join("sys");
            symlink(&real, sys.join("class/block").join(name)).unwrap();
            symlink(&real, sys.join("dev/block").join(number)).unwrap();
        }

        /// A disk with one partition.
        fn disk(&self, name: &str, major: u32, rotational: &str) {
            self.device(&format!("usb/{name}"), &format!("{major}:0"));
            self.write(
                &format!("sys/devices/usb/{name}/queue/rotational"),
                rotational,
            );
            self.device(&format!("usb/{name}/{name}1"), &format!("{major}:1"));
            self.write(&format!("sys/devices/usb/{name}/{name}1/partition"), "1");
        }

        fn mapped(&self, name: &str, number: &str, label: &str, below: &[&str]) {
            self.device(&format!("virtual/{name}"), number);
            let dir = format!("sys/devices/virtual/{name}");
            self.write(&format!("{dir}/dm/name"), label);
            // What the device itself says must not matter.
            self.write(&format!("{dir}/queue/rotational"), "0");
            for b in below {
                self.write(&format!("{dir}/slaves/{b}"), "");
            }
        }

        fn storage(&self, mount: &str) -> Storage {
            let mounts = Mounts::parse(mount.as_bytes(), b"");
            System::new(self.0.path()).storage(Path::new("/m/dir"), &mounts)
        }

        fn kind(&self, mount: &str) -> StorageKind {
            self.storage(mount).kind
        }
    }

    use StorageKind::{Fast, Network, Rotating, Unknown};

    #[test]
    fn partitions() {
        let f = Fake::new();
        f.disk("sda", 8, "1");
        f.disk("nvme0n1", 259, "0");
        assert_eq!(f.kind("1 0 8:1 / /m rw - ext4 /dev/sda1 rw"), Rotating);
        assert_eq!(f.kind("1 0 259:1 / /m rw - ext4 /dev/root rw"), Fast);
        // ntfs-3g
        assert_eq!(f.kind("1 0 8:1 / /m rw - fuseblk /dev/sda1 rw"), Rotating);
        // Found by name, if the number is unknown.
        assert_eq!(f.kind("1 0 0:9 / /m rw - ext4 /dev/sda1 rw"), Rotating);
    }

    #[test]
    fn layers() {
        let f = Fake::new();
        f.disk("sda", 8, "1");
        f.disk("sdb", 9, "0");
        f.mapped("dm-0", "253:0", "veracrypt1", &["sda1"]);
        f.mapped("dm-1", "253:1", "luks", &["sdb1"]);
        // LVM on LUKS over both disks.
        f.mapped("dm-2", "253:2", "vg-data", &["dm-0", "dm-1"]);
        let on = |n: u32| format!("1 0 253:{n} / /m rw - ext4 /dev/mapper/x rw");
        assert_eq!(f.kind(&on(0)), Rotating);
        assert_eq!(f.kind(&on(1)), Fast);
        let all = f.storage(&on(2));
        assert_eq!((all.kind, all.disks.len()), (Rotating, 2));
        // A device that contains itself does not lead to an endless recursion.
        f.mapped("dm-3", "253:3", "loop", &["dm-3"]);
        assert_eq!(f.kind(&on(3)), Unknown);

        f.device("virtual/loop0", "7:0");
        f.write("sys/devices/virtual/loop0/loop/backing_file", "/img/file");
        let mounts = "1 0 7:0 / /m rw - ext4 /dev/loop0 rw\n2 0 8:1 / /img rw - ext4 /dev/sda1 rw";
        assert_eq!(f.kind(mounts), Rotating);
    }

    #[test]
    fn btrfs() {
        let f = Fake::new();
        f.disk("sda", 8, "0");
        f.disk("sdb", 9, "1");
        f.mapped("dm-0", "253:0", "crypt", &["sdb1"]);
        f.write("sys/fs/btrfs/features/x", "");
        f.write("sys/fs/btrfs/uuid1/devices/sda1", "");
        f.write("sys/fs/btrfs/uuid2/devices/dm-0", "");
        assert_eq!(f.kind("1 0 0:50 / /m rw - btrfs /dev/sda1 rw"), Fast);
        assert_eq!(
            f.kind("1 0 0:51 / /m rw - btrfs /dev/mapper/crypt rw"),
            Rotating
        );
        // All devices of the filesystem count, not only the one that is mentioned.
        f.write("sys/fs/btrfs/uuid1/devices/sdb1", "");
        assert_eq!(f.kind("1 0 0:50 / /m rw - btrfs /dev/sda1 rw"), Rotating);
    }

    #[test]
    fn the_disk_knows_better_than_the_adapter() {
        let f = Fake::new();
        f.disk("sda", 8, "1");
        f.disk("sdb", 9, "0");
        f.write(
            "run/udev/data/b8:0",
            "E:ID_BUS=ata\nE:ID_ATA_ROTATION_RATE_RPM=0",
        );
        f.write("run/udev/data/b9:0", "E:ID_ATA_ROTATION_RATE_RPM=5400");
        assert_eq!(f.kind("1 0 8:1 / /m rw - ext4 /dev/sda1 rw"), Fast);
        assert_eq!(f.kind("1 0 9:1 / /m rw - ext4 /dev/sdb1 rw"), Rotating);
    }

    #[test]
    fn slow_targets() {
        let f = Fake::new();
        f.disk("sda", 8, "1");
        f.disk("sdb", 9, "0");
        f.disk("sdc", 10, "1");
        f.device("pci/sdd", "11:0");
        f.write("sys/devices/pci/sdd/queue/rotational", "1");
        f.write("run/udev/data/b10:0", "E:ID_MODEL=WDC_WD50NDZW-11BCSS1");
        f.mapped("dm-0", "253:0", "crypt", &["sdc1"]);
        let mode = |number: &str, setting| {
            let m = format!("1 0 {number} / /m rw - ext4 /dev/x rw");
            let mounts = Mounts::parse(m.as_bytes(), b"");
            System::new(f.0.path()).write_mode(setting, Path::new("/m"), &mounts)
        };
        let auto = |number| mode(number, SlowTarget::Auto).mode;
        assert_eq!(auto("8:1"), SlowTarget::Bounded);
        assert_eq!(auto("9:1"), SlowTarget::Off);
        assert_eq!(auto("253:0"), SlowTarget::Smr);
        assert_eq!(auto("11:0"), SlowTarget::Off, "not USB");
        assert_eq!(
            mode("10:1", SlowTarget::Auto).to_string(),
            "smr (auto: known SMR disk WDC WD50NDZW-11BCSS1)"
        );
        // What the job says is not questioned.
        assert_eq!(mode("10:1", SlowTarget::Off).mode, SlowTarget::Off);
        assert!(!mode("9:1", SlowTarget::Smr).automatic);
    }

    #[test]
    fn without_a_device() {
        let f = Fake::new();
        assert_eq!(f.kind("1 0 0:9 / /m rw - cifs //server/share rw"), Network);
        assert_eq!(f.kind("1 0 0:9 / /m rw - nfs4 server:/share rw"), Network);
        assert_eq!(f.kind("1 0 0:9 / /m rw - tmpfs tmpfs rw"), Fast);
        assert_eq!(f.kind("1 0 0:9 / /m rw - fuse.sshfs host: rw"), Unknown);
        assert_eq!(f.kind("1 0 8:1 / /m rw - ext4 /dev/sda1 rw"), Unknown);
        assert_eq!(f.kind(""), Unknown);
    }

    #[test]
    fn threads_and_order() {
        let f = Fake::new();
        f.disk("sda", 8, "1");
        f.device("usb/sda/sda2", "8:2");
        f.write("sys/devices/usb/sda/sda2/partition", "2");
        f.disk("sdb", 9, "1");
        f.disk("sdc", 10, "0");
        let on = |number: &str, specified| {
            let m = format!("1 0 {number} / /m rw - ext4 /dev/x rw");
            ScanThreads::new(f.storage(&m), specified)
        };
        let (a1, a2, b, ssd) = (
            on("8:1", None),
            on("8:2", None),
            on("9:1", None),
            on("10:1", None),
        );
        assert_eq!((a1.threads, a1.option()), (1, Some(1)));
        assert_eq!(ssd.option(), None);
        assert_eq!(a1.to_string(), "1 thread (hard disk)");
        // Two partitions of the same disk.
        assert!(a1.compete(&a2));
        assert!(!a1.compete(&b));
        assert!(!ssd.compete(&ssd.clone()));

        assert_eq!(on("8:1", Some(6)).option(), Some(6));
        assert_eq!(on("10:1", Some(6)).option(), Some(6));
        assert_eq!(
            on("8:1", Some(6)).to_string(),
            "6 threads (hard disk, specified)"
        );
        assert!(Network.threads().unwrap() <= NETWORK_THREADS);
    }
}
