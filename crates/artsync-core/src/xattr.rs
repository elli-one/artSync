//! Extended attributes: reading them for the comparison and copying them.

use std::collections::BTreeMap;
use std::path::Path;

use rustix::fs::{XattrFlags, getxattr, lgetxattr, listxattr, llistxattr, lremovexattr, lsetxattr};
use rustix::io::Errno;

/// Which attributes are compared.
#[derive(Debug, Clone, Copy, Default)]
pub struct XattrSelection {
    /// `user.*`
    pub user: bool,
    /// `system.posix_acl_*`
    pub acl: bool,
}

impl XattrSelection {
    pub fn any(self) -> bool {
        self.user || self.acl
    }

    fn wants(self, name: &[u8]) -> bool {
        (self.user && name.starts_with(b"user."))
            || (self.acl && name.starts_with(b"system.posix_acl_"))
    }
}

/// Reads the selected attributes. A filesystem without attributes yields an empty map.
pub fn read(
    path: &Path,
    follow: bool,
    sel: XattrSelection,
) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, Errno> {
    // 64 KiB is the kernel limit for both the list and a single value.
    let mut buf = vec![0u8; 65536];
    let len = if follow {
        listxattr(path, &mut buf[..])
    } else {
        llistxattr(path, &mut buf[..])
    };
    let len = match len {
        Ok(n) => n,
        Err(Errno::NOTSUP) => 0,
        Err(e) => return Err(e),
    };
    let names: Vec<Vec<u8>> = buf[..len]
        .split(|&b| b == 0)
        .filter(|n| sel.wants(n))
        .map(<[u8]>::to_vec)
        .collect();
    let mut out = BTreeMap::new();
    for name in names {
        let n = if follow {
            getxattr(path, name.as_slice(), &mut buf[..])?
        } else {
            lgetxattr(path, name.as_slice(), &mut buf[..])?
        };
        out.insert(name, buf[..n].to_vec());
    }
    Ok(out)
}

/// Makes the selected attributes of `to` equal to those of `from`.
pub fn copy(from: &Path, follow: bool, to: &Path, sel: XattrSelection) -> Result<(), Errno> {
    let wanted = read(from, follow, sel)?;
    let present = read(to, false, sel)?;
    for name in present.keys().filter(|n| !wanted.contains_key(*n)) {
        lremovexattr(to, name.as_slice())?;
    }
    for (name, value) in &wanted {
        if present.get(name) != Some(value) {
            lsetxattr(to, name.as_slice(), value, XattrFlags::empty())?;
        }
    }
    Ok(())
}
