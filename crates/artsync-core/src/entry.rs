use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, Serializer};

/// Timestamp with nanosecond precision, as returned by `stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}

impl Timestamp {
    fn as_nanos(self) -> i128 {
        i128::from(self.secs) * 1_000_000_000 + i128::from(self.nanos)
    }

    /// Absolute difference in nanoseconds.
    pub fn abs_diff_ns(self, other: Self) -> u128 {
        (self.as_nanos() - other.as_nanos()).unsigned_abs()
    }

    /// Absolute difference in milliseconds.
    pub fn abs_diff_ms(self, other: Self) -> u64 {
        u64::try_from(self.abs_diff_ns(other) / 1_000_000).unwrap_or(u64::MAX)
    }
}

/// Serializes a path as a string; bytes that are not valid UTF-8 are replaced. (The
/// implementation in serde fails on such paths, which are legal on Linux.)
pub(crate) fn ser_path<S: Serializer>(p: &Path, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&p.to_string_lossy())
}

pub(crate) fn ser_opt_path<S: Serializer>(p: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
    match p {
        Some(p) => s.serialize_some(&p.to_string_lossy()),
        None => s.serialize_none(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    File,
    Dir,
    Symlink {
        #[serde(serialize_with = "ser_path")]
        target: PathBuf,
    },
    /// FIFO, socket or device file; never copied.
    Other,
}

impl Kind {
    pub fn is_dir(&self) -> bool {
        matches!(self, Kind::Dir)
    }

    pub fn is_symlink(&self) -> bool {
        matches!(self, Kind::Symlink { .. })
    }

    /// Same type of entry; the target of a symlink does not matter.
    pub fn same_type(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// An entry of a scan result. `rel_path` is relative to the scan root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    #[serde(serialize_with = "ser_path")]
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
    pub(crate) fn from_statx(rel_path: PathBuf, kind: Kind, st: &rustix::fs::Statx) -> Self {
        let size = if matches!(kind, Kind::File) {
            st.stx_size
        } else {
            0
        };
        Self {
            rel_path,
            kind,
            size,
            mtime: Timestamp {
                secs: st.stx_mtime.tv_sec,
                nanos: st.stx_mtime.tv_nsec,
            },
            mode: u32::from(st.stx_mode) & 0o7777,
            uid: st.stx_uid,
            gid: st.stx_gid,
            dev: rustix::fs::makedev(st.stx_dev_major, st.stx_dev_minor),
            ino: st.stx_ino,
            nlink: u64::from(st.stx_nlink),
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
