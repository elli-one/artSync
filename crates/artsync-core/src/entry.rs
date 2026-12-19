use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use serde::Serialize;

/// Timestamp with nanosecond precision, as returned by `stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}

impl Timestamp {
    /// Absolute difference in milliseconds.
    pub fn abs_diff_ms(self, other: Self) -> u64 {
        let a = i128::from(self.secs) * 1_000_000_000 + i128::from(self.nanos);
        let b = i128::from(other.secs) * 1_000_000_000 + i128::from(other.nanos);
        u64::try_from((a - b).unsigned_abs() / 1_000_000).unwrap_or(u64::MAX)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Kind {
    File,
    Dir,
    Symlink {
        target: PathBuf,
    },
    /// FIFO, socket or device file; never copied.
    Other,
}

impl Kind {
    pub fn is_dir(&self) -> bool {
        matches!(self, Kind::Dir)
    }
}

/// An entry of a scan result. `rel_path` is relative to the scan root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub rel_path: PathBuf,
    pub kind: Kind,
    pub size: u64,
    pub mtime: Timestamp,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
}

impl Entry {
    pub(crate) fn from_metadata(rel_path: PathBuf, kind: Kind, md: &Metadata) -> Self {
        let size = if matches!(kind, Kind::File) {
            md.size()
        } else {
            0
        };
        Self {
            rel_path,
            kind,
            size,
            mtime: Timestamp {
                secs: md.mtime(),
                nanos: u32::try_from(md.mtime_nsec()).unwrap_or(0),
            },
            mode: md.mode() & 0o7777,
            uid: md.uid(),
            gid: md.gid(),
            dev: md.dev(),
            ino: md.ino(),
            nlink: md.nlink(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_diff() {
        let a = Timestamp {
            secs: 10,
            nanos: 500_000_000,
        };
        let b = Timestamp { secs: 12, nanos: 0 };
        assert_eq!(a.abs_diff_ms(b), 1500);
        assert_eq!(b.abs_diff_ms(a), 1500);
    }
}
