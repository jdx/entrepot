//! Free space and the size of directories.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    measure(path, false).bytes
}

/// Whether both are on the same filesystem, and so share its free space.
pub fn same(a: &Path, b: &Path) -> bool {
    let device = |path| fs::metadata(path).map(|meta| meta.dev());
    matches!((device(a), device(b)), (Ok(a), Ok(b)) if a == b)
}

/// Device and inode.
type Id = (u64, u64);

/// What closed directories contain. Files with several links are left out, since
/// they may count elsewhere.
pub type Closed = HashMap<Id, u64>;

#[derive(Debug, Default)]
pub struct Measured {
    pub bytes: u64,
    /// Something could not be looked into, so it takes more than `bytes`.
    pub partial: bool,
    /// The directories that were opened.
    pub closed: Closed,
}

/// What a directory takes on disk. With `open`, directories that a command
/// closed are opened for a moment, so nothing may be running there.
pub fn measure(path: &Path, open: bool) -> Measured {
    let walk = if open {
        Walk::opening()
    } else {
        Walk::default()
    };
    walk.measure(&[path.to_owned()])
}

/// How to measure directories.
#[derive(Default)]
pub struct Walk {
    open: bool,
    known: Closed,
    /// Ends it early. What was opened is closed again.
    pub stop: Arc<AtomicBool>,
    linked: HashSet<Id>,
    /// The part of the size that files with several links have no share in.
    unlinked: u64,
    measured: Measured,
}

impl Walk {
    /// Open closed directories for a moment. Nothing may be running there.
    pub fn opening() -> Self {
        Self {
            open: true,
            ..Self::default()
        }
    }

    /// Leave closed directories alone, but count what they are known to contain.
    pub fn knowing(known: Closed) -> Self {
        Self {
            known,
            ..Self::default()
        }
    }

    /// What directories take together. A file with links in several counts once.
    pub fn measure(mut self, paths: &[PathBuf]) -> Measured {
        for path in paths {
            self.add(path);
        }
        self.measured
    }

    /// Returns false if there is something that can't be looked at.
    fn add(&mut self, path: &Path) -> bool {
        let vanished = |e: &io::Error| {
            use io::ErrorKind::{NotADirectory, NotFound};
            matches!(e.kind(), NotFound | NotADirectory)
        };
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) => {
                self.measured.partial |= !vanished(&e);
                return vanished(&e);
            }
        };
        let id = (meta.dev(), meta.ino());
        let size = meta.blocks() * 512;
        if meta.is_dir() || meta.nlink() == 1 {
            self.unlinked += size;
        } else if !self.linked.insert(id) {
            // Cargo links its output into place, which takes space only once.
            return true;
        }
        self.measured.bytes += size;
        if !meta.is_dir() {
            return true;
        }
        let mode = meta.mode() & 0o7777;
        let set = |mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
        let opened = self.open && mode & 0o500 != 0o500 && set(mode | 0o700).is_ok();
        let before = self.unlinked;
        let mut seen = true;
        match fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    if self.stop.load(Ordering::Relaxed) {
                        self.measured.partial = true;
                        break;
                    }
                    seen &= entry.is_ok_and(|entry| self.add(&entry.path()));
                }
            }
            Err(e) => seen = vanished(&e),
        }
        self.measured.partial |= !seen;
        if opened {
            let _ = set(mode);
            self.measured.closed.insert(id, self.unlinked - before);
        } else if !seen {
            self.measured.bytes += self.known.get(&id).unwrap_or(&0);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystems_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("in")).unwrap();
        assert!(same(dir.path(), &dir.path().join("in")));
        assert!(!same(dir.path(), Path::new("/proc")));
        assert!(!same(dir.path(), &dir.path().join("missing")));
    }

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
    fn closed_directories_count() {
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        fs::create_dir_all(closed.join("in")).unwrap();
        fs::write(closed.join("in/a"), vec![1; 100_000]).unwrap();
        let full = usage(dir.path());
        for mode in [0o000, 0o400, 0o200] {
            fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
            let seen = measure(dir.path(), false);
            // Root can look anywhere.
            assert_eq!(seen.partial, seen.bytes < full, "{mode:o}");
            let opened = measure(dir.path(), true);
            assert_eq!((opened.bytes, opened.partial), (full, false), "{mode:o}");
            let after = fs::metadata(&closed).unwrap().mode() & 0o777;
            assert_eq!(after, mode, "it is as it was");
            let walk = Walk::knowing(opened.closed);
            let known = walk.measure(&[dir.path().to_owned()]).bytes;
            assert_eq!(known, full, "{mode:o}");
        }
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!measure(&dir.path().join("missing"), false).partial);
    }

    #[test]
    fn space_adds_up() {
        let space = Space::of(Path::new("/")).unwrap();
        assert!(space.free <= space.total && space.total > 0);
    }
}
