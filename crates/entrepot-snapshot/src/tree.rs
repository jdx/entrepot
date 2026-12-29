//! Filesystem steps that both sides need.

use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// What the filesystem says about a file without reading it. Any change to the
/// file changes this: `ctime` can't be set by a program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stat {
    pub size: u64,
    pub mode: u32,
    pub mtime: i64,
    pub ctime: i64,
    pub inode: u64,
}

pub(crate) const SECOND: i64 = 1_000_000_000;

impl Stat {
    pub fn of(meta: &Metadata) -> Self {
        Self {
            size: meta.size(),
            mode: meta.mode(),
            mtime: meta.mtime() * SECOND + meta.mtime_nsec(),
            ctime: meta.ctime() * SECOND + meta.ctime_nsec(),
            inode: meta.ino(),
        }
    }

    pub fn permissions(&self) -> u32 {
        self.mode & 0o777
    }
}

/// Nanoseconds since 1970, by the clock that file times use.
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

/// Open a file to read it. When a named pipe has taken its place, this returns
/// instead of waiting for someone who writes to it.
pub(crate) fn open(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// A missing file is `None`; so is one below something that isn't a directory.
pub(crate) fn lstat(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Delete whatever is at `path`, including directories a program made
/// read-only. Nothing there is fine; links are not followed.
pub fn remove_all(path: &Path) -> io::Result<()> {
    let Some(meta) = lstat(path)? else {
        return Ok(());
    };
    if !meta.is_dir() {
        return fs::remove_file(path);
    }
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_writable(path)?;
            fs::remove_dir_all(path)
        }
        other => other,
    }
}

/// About what `path` takes on disk, at least: a file with another name may
/// still be there under that, and closed directories are not looked into.
pub(crate) fn size(path: &Path) -> i64 {
    let Ok(Some(meta)) = lstat(path) else {
        return 0;
    };
    if !meta.is_dir() && meta.nlink() > 1 {
        return 0;
    }
    let mut size = i64::try_from(meta.blocks() * 512).unwrap_or(i64::MAX);
    if meta.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            size = size.saturating_add(self::size(&entry.path()));
        }
    }
    size
}

/// Delete what is at `path` unless it is a file that has no other name. Files
/// of entrepot are like that. A command can put something else in their place:
/// a link to a file that isn't entrepot's, or a pipe, which can't be read.
pub fn remove_unless_own(path: &Path) -> io::Result<()> {
    match lstat(path)? {
        Some(meta) if !meta.is_file() || meta.nlink() > 1 => remove_all(path),
        _ => Ok(()),
    }
}

fn make_writable(dir: &Path) -> io::Result<()> {
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            make_writable(&entry.path())?;
        }
    }
    Ok(())
}
