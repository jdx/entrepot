//! Free space and the size of directories.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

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

/// What directories take together. A file with links in several counts once.
/// `open` is as for [`measure`].
pub fn usage_together(paths: &[PathBuf], open: bool) -> u64 {
    let (mut linked, mut measured) = (HashSet::new(), Measured::default());
    for path in paths {
        add(path, open, &mut linked, &mut measured);
    }
    measured.bytes
}

/// Whether both are on the same filesystem, and so share its free space.
pub fn same(a: &Path, b: &Path) -> bool {
    let device = |path| fs::metadata(path).map(|meta| meta.dev());
    matches!((device(a), device(b)), (Ok(a), Ok(b)) if a == b)
}

#[derive(Debug, Default)]
pub struct Measured {
    pub bytes: u64,
    /// Something could not be looked into, so it takes more than `bytes`.
    pub partial: bool,
}

/// What a directory takes on disk. With `open`, directories that a command
/// closed are opened for a moment, so nothing may be running there.
pub fn measure(path: &Path, open: bool) -> Measured {
    let mut measured = Measured::default();
    add(path, open, &mut HashSet::new(), &mut measured);
    measured
}

fn add(path: &Path, open: bool, linked: &mut HashSet<(u64, u64)>, to: &mut Measured) {
    let vanished = |e: &io::Error| {
        use io::ErrorKind::{NotADirectory, NotFound};
        matches!(e.kind(), NotFound | NotADirectory)
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) => {
            to.partial |= !vanished(&e);
            return;
        }
    };
    // Cargo links its output into place, which takes space only once.
    if !meta.is_dir() && meta.nlink() > 1 && !linked.insert((meta.dev(), meta.ino())) {
        return;
    }
    to.bytes += meta.blocks() * 512;
    if !meta.is_dir() {
        return;
    }
    let mode = meta.mode() & 0o7777;
    let set = |mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
    let opened = open && mode & 0o500 != 0o500 && set(mode | 0o700).is_ok();
    match fs::read_dir(path) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => add(&entry.path(), open, linked, to),
                    Err(_) => to.partial = true,
                }
            }
        }
        Err(e) => to.partial |= !vanished(&e),
    }
    if opened {
        let _ = set(mode);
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
