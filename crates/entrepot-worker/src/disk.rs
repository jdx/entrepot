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
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Copy)]
pub struct Space {
    /// What an account without special rights can still use.
    pub free: u64,
    pub used: u64,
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
        let (free, unused, total, unit) = (
            stat.f_bavail as u64,
            stat.f_bfree as u64,
            stat.f_blocks as u64,
            stat.f_frsize as u64,
        );
        Ok(Self {
            free: free * unit,
            used: total.saturating_sub(unused) * unit,
            total: total * unit,
            files: if stat.f_files == 0 {
                1.0
            } else {
                stat.f_favail as f64 / stat.f_files as f64
            },
        })
    }

    /// How full it is, as `df` counts: without what only root can use.
    pub fn percent(&self) -> u8 {
        let all = self.used + self.free;
        if all == 0 {
            return 100;
        }
        (u128::from(self.used) * 100).div_ceil(u128::from(all)) as u8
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

/// What each directory contained when it was last looked into, with the size of
/// each entry itself.
pub type Contents = HashMap<Id, Vec<(Id, u64)>>;

#[derive(Debug, Default)]
pub struct Measured {
    pub bytes: u64,
    /// Something could not be looked into, so it takes more than `bytes`.
    pub partial: bool,
    /// Only if the [`Walk`] remembers it.
    pub contents: Contents,
    /// All that counted, likewise.
    pub counted: HashSet<Id>,
}

/// An earlier measurement that could not look everywhere.
#[derive(Debug)]
pub struct Incomplete {
    pub begin: SystemTime,
    pub counted: HashSet<Id>,
}

impl Incomplete {
    /// Whether this was there already, where that measurement couldn't see it.
    fn missed(&self, id: Id, meta: &fs::Metadata) -> bool {
        // The clock of the filesystem is a few milliseconds behind.
        let old = |created| created + Duration::from_millis(20) < self.begin;
        !self.counted.contains(&id) && meta.created().is_ok_and(old)
    }
}

/// What a directory takes on disk. With `open`, directories that a command
/// closed are opened for a moment, so nothing may be running there.
pub fn measure(path: &Path, open: bool) -> Measured {
    let walk = Walk {
        open,
        ..Walk::default()
    };
    walk.measure(&[path.to_owned()])
}

/// How to measure directories.
#[derive(Default)]
pub struct Walk {
    open: bool,
    /// What closed directories contained, if it is to be remembered.
    known: Option<Contents>,
    /// What this one missed counts nothing now either.
    pub earlier: Option<Arc<Incomplete>>,
    /// Ends it early. What was opened is closed again.
    pub stop: Arc<AtomicBool>,
    /// What has counted. Without `known`, only what could be found again: files
    /// with several links.
    counted: HashSet<Id>,
    closed: Vec<Id>,
    measured: Measured,
}

impl Walk {
    /// Open closed directories for a moment, and remember what is in all of them.
    /// Nothing may be running there.
    pub fn opening() -> Self {
        Self {
            open: true,
            ..Self::knowing(Contents::new())
        }
    }

    /// Leave closed directories alone, but count what they are known to contain.
    pub fn knowing(known: Contents) -> Self {
        Self {
            known: Some(known),
            ..Self::default()
        }
    }

    /// What directories take together. A file with links in several counts once.
    pub fn measure(mut self, paths: &[PathBuf]) -> Measured {
        for path in paths {
            // `partial` tells if it can't be looked at.
            let _ = self.add(path);
        }
        // After all others, since something may have been moved or linked from
        // them to where it can be seen.
        for dir in std::mem::take(&mut self.closed) {
            self.add_known(dir);
        }
        if self.known.is_some() {
            self.measured.counted = self.counted;
        }
        self.measured
    }

    /// Returns what was found, if anything, and an error if it can't be looked
    /// at.
    fn add(&mut self, path: &Path) -> Result<Option<(Id, u64)>, ()> {
        let vanished = |e: &io::Error| {
            use io::ErrorKind::{NotADirectory, NotFound};
            matches!(e.kind(), NotFound | NotADirectory)
        };
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if vanished(&e) => return Ok(None),
            Err(_) => {
                self.measured.partial = true;
                return Err(());
            }
        };
        let id = (meta.dev(), meta.ino());
        let missed = |earlier: &Arc<Incomplete>| earlier.missed(id, &meta);
        let size = if self.earlier.as_ref().is_some_and(missed) {
            0
        } else {
            meta.blocks() * 512
        };
        let found = Ok(Some((id, size)));
        let again = self.known.is_some() || (!meta.is_dir() && meta.nlink() > 1);
        if again && !self.counted.insert(id) {
            // Cargo links its output into place, which takes space only once.
            return found;
        }
        self.measured.bytes += size;
        if !meta.is_dir() {
            return found;
        }
        let mode = meta.mode() & 0o7777;
        let set = |mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
        let opened = self.open && mode & 0o500 != 0o500 && set(mode | 0o700).is_ok();
        let mut inside = Vec::new();
        let mut closed = false;
        match fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    if self.stop.load(Ordering::Relaxed) {
                        self.measured.partial = true;
                        break;
                    }
                    match entry.map_err(|_| ()).and_then(|e| self.add(&e.path())) {
                        Ok(found) => inside.extend(found.filter(|_| self.known.is_some())),
                        Err(()) => closed = true,
                    }
                }
            }
            Err(e) => closed = !vanished(&e),
        }
        self.measured.partial |= closed;
        if opened {
            let _ = set(mode);
        }
        if closed {
            self.closed.push(id);
        } else if self.known.is_some() {
            self.measured.contents.insert(id, inside);
        }
        found
    }

    /// Count what was in a directory that can't be looked into any more.
    fn add_known(&mut self, dir: Id) {
        let Some(inside) = self.known.as_mut().and_then(|known| known.remove(&dir)) else {
            return;
        };
        for (id, size) in &inside {
            if self.counted.insert(*id) {
                self.measured.bytes += size;
                self.add_known(*id);
            }
        }
        self.measured.contents.insert(dir, inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_round_up_only_what_is_not_whole() {
        let percent = |used, free| {
            let (total, files) = (used + free, 1.0);
            let space = Space {
                used,
                free,
                total,
                files,
            };
            space.percent()
        };
        assert_eq!(percent(55 << 30, 45 << 30), 55);
        assert_eq!(percent((55 << 30) + 1, 45 << 30), 56);
        assert_eq!((percent(0, 0), percent(1, 0)), (100, 100));
    }

    #[test]
    fn filesystems_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("in")).unwrap();
        assert!(same(dir.path(), &dir.path().join("in")));
        assert!(!same(dir.path(), Path::new("/dev")));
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
        let set = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
        for mode in [0o000, 0o400, 0o200] {
            set(mode);
            let seen = measure(dir.path(), false);
            // Root can look anywhere.
            assert_eq!(seen.partial, seen.bytes < full, "{mode:o}");
            let opened = measure(dir.path(), true);
            assert_eq!((opened.bytes, opened.partial), (full, false), "{mode:o}");
            let after = fs::metadata(&closed).unwrap().mode() & 0o777;
            assert_eq!(after, mode, "it is as it was");
            let paths = [dir.path().to_owned()];
            set(0o700);
            let seen = Walk::opening().measure(&paths).contents;
            set(mode);
            // Also when it is measured again and again.
            let again = Walk::knowing(seen).measure(&paths).contents;
            let known = Walk::knowing(again).measure(&paths).bytes;
            assert_eq!(known, full, "{mode:o}");
        }
        set(0o700);
        assert!(!measure(&dir.path().join("missing"), false).partial);
    }

    #[test]
    fn space_adds_up() {
        let space = Space::of(Path::new("/")).unwrap();
        assert!(space.free <= space.total && space.total > 0);
    }
}
