//! Free space on a disk.

use std::io;
use std::path::Path;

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
    #[cfg(unix)]
    pub fn of(path: &Path) -> io::Result<Self> {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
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

    #[cfg(windows)]
    pub fn of(path: &Path) -> io::Result<Self> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let path = crate::machine::wide(path.as_os_str());
        let (mut free, mut total) = (0, 0);
        // SAFETY: `path` ends in NUL and the numbers are writable for the call.
        let done = unsafe {
            GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            free,
            // Both count what this account may use, if it has a quota.
            used: total.saturating_sub(free),
            total,
            // NTFS and ReFS make room for them as needed.
            files: 1.0,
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
    fn space_adds_up() {
        let space = Space::of(Path::new("/")).unwrap();
        assert!(space.free <= space.total && space.total > 0);
    }
}
