//! Free space and the size of directories.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub struct Space {
    pub free: u64,
    pub total: u64,
    /// Files that can still be created, as a share from 0 to 1.
    pub files: f64,
}

impl Space {
    pub fn of(path: &Path) -> io::Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: an all-zero `statvfs` is a valid value of that plain C struct.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` ends in NUL and `stat` is writable for the call.
        if unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // The types of these fields differ between systems.
        #[allow(clippy::unnecessary_cast)]
        let (free, total, unit) = (
            stat.f_bavail as u64,
            stat.f_blocks as u64,
            stat.f_frsize as u64,
        );
        Ok(Self {
            free: free * unit,
            total: total * unit,
            files: if stat.f_files == 0 {
                1.0
            } else {
                stat.f_favail as f64 / stat.f_files as f64
            },
        })
    }

    pub fn below(&self, bytes: u64) -> bool {
        self.free < bytes || self.files < 0.01
    }
}

/// What a directory takes on disk. Files that vanish meanwhile don't count.
pub fn usage(path: &Path) -> u64 {
    fn walk(path: &Path, linked: &mut HashSet<(u64, u64)>) -> u64 {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return 0;
        };
        // Cargo links its output into place, which takes space only once.
        if !meta.is_dir() && meta.nlink() > 1 && !linked.insert((meta.dev(), meta.ino())) {
            return 0;
        }
        let mut bytes = meta.blocks() * 512;
        if meta.is_dir()
            && let Ok(entries) = fs::read_dir(path)
        {
            for entry in entries.flatten() {
                bytes += walk(&entry.path(), linked);
            }
        }
        bytes
    }
    walk(path, &mut HashSet::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_count_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), vec![1; 100_000]).unwrap();
        let one = usage(dir.path());
        assert!(one >= 100_000);
        fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        assert_eq!(usage(dir.path()), one);
    }

    #[test]
    fn space_adds_up() {
        let space = Space::of(Path::new("/")).unwrap();
        assert!(space.free <= space.total && space.total > 0);
    }
}
