//! `~/.config/entrepot/worker.toml`: how much of the machine entrepot may use.

use crate::disk::Space;
use entrepot_core::size::Size;
use jdx_err::{Context as _, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    max_jobs: Option<usize>,
    max_size: Option<Size>,
    max_run_size: Option<Size>,
    min_free: Option<Size>,
    max_idle_hours: Option<u64>,
    min_free_memory: Option<Size>,
    nice: Option<i32>,
    path: Vec<PathBuf>,
    shared: BTreeMap<String, SharedFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedFile {
    path: PathBuf,
    max_size: Size,
    #[serde(default)]
    clean: Vec<String>,
}

/// A directory that runs fill but that belongs to another tool, such as a build
/// cache. entrepot watches its size and leaves the deleting to that tool.
#[derive(Debug, Clone)]
pub struct Shared {
    pub name: String,
    pub path: PathBuf,
    pub max_size: u64,
    /// The tool's own command to tidy up, if it has one.
    pub clean: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// How many commands run at the same time.
    pub max_jobs: usize,
    /// How much disk space all copies may use together.
    pub max_size: u64,
    /// How much disk space one run may add before it is stopped.
    pub max_run_size: u64,
    /// Below this much free space, idle copies are deleted and no command starts.
    pub min_free: u64,
    /// Copies are deleted after this long without use.
    pub max_idle: Duration,
    /// A command waits until this much memory is available.
    pub min_free_memory: u64,
    pub nice: i32,
    /// Directories to put first on `PATH`.
    pub path: Vec<PathBuf>,
    pub shared: Vec<Shared>,
}

const GIB: u64 = 1 << 30;

impl Config {
    pub fn load(root: &Path) -> Result<Self> {
        let home = std::env::home_dir().unwrap_or_default();
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join(".config"), PathBuf::from);
        let path = dir.join("entrepot/worker.toml");
        let file: File = match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .wrap_err_with(|| format!("{} on the worker is not valid", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => File::default(),
            Err(e) => return Err(e).wrap_err_with(|| format!("could not read {}", path.display())),
        };
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let disk = Space::of(root)?.total;
        let memory = memory().map_or(0, |memory| memory.total);
        let max_size = file.max_size.map_or((disk / 5).min(100 * GIB), |s| s.0);
        let expand = |p: PathBuf| p.strip_prefix("~").map(|rest| home.join(rest)).unwrap_or(p);
        Ok(Self {
            max_jobs: file.max_jobs.unwrap_or(cpus / 16).max(1),
            max_size,
            max_run_size: file.max_run_size.map_or(max_size / 4, |s| s.0),
            min_free: file.min_free.map_or((disk / 10).min(50 * GIB), |s| s.0),
            max_idle: Duration::from_secs(file.max_idle_hours.unwrap_or(72) * 3600),
            min_free_memory: file
                .min_free_memory
                .map_or((memory / 10).min(4 * GIB), |s| s.0),
            nice: file.nice.unwrap_or(5),
            path: file.path.into_iter().map(expand).collect(),
            shared: file
                .shared
                .into_iter()
                .map(|(name, shared)| Shared {
                    name,
                    path: expand(shared.path),
                    max_size: shared.max_size.0,
                    clean: shared.clean,
                })
                .collect(),
        })
    }

    /// Below this much free space, a running command is stopped.
    pub fn full(&self) -> u64 {
        self.min_free / 5
    }
}

/// Bytes of memory in this machine, and how many of them a command could get
/// without pushing others out.
#[derive(Debug, Clone, Copy)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// The size of the pages that the system counts. Those of a program made for
    /// Intel are smaller on Apple silicon.
    safe static vm_kernel_page_size: libc::vm_size_t;
}

#[cfg(target_os = "macos")]
pub fn memory() -> Option<Memory> {
    /// Asking for it again would count one more user of it each time.
    #[allow(deprecated)] // only moved to another crate
    static HOST: std::sync::LazyLock<libc::mach_port_t> =
        // SAFETY: no memory is involved.
        std::sync::LazyLock::new(|| unsafe { libc::mach_host_self() });
    let total = crate::process::sysctl::<u64>(c"hw.memsize")?;
    // SAFETY: an all-zero value of this plain C struct is valid.
    let mut pages: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `pages` is writable for `count` numbers.
    let result = unsafe {
        libc::host_statistics64(
            *HOST,
            libc::HOST_VM_INFO64,
            (&raw mut pages).cast(),
            &raw mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    let page = vm_kernel_page_size as u64;
    Some(Memory {
        total,
        available: (available_pages(&pages) * page).min(total),
    })
}

/// Pages that are free, or a copy of what is on the disk, or of no use to their
/// owner. What programs use counts as taken even if they haven't touched it for
/// a while. `kern.memorystatus_level` takes that for available.
#[cfg(target_os = "macos")]
fn available_pages(pages: &libc::vm_statistics64) -> u64 {
    // The free ones include those read ahead from the disk, which are counted
    // again as copies.
    u64::from(pages.free_count.saturating_sub(pages.speculative_count))
        + u64::from(pages.external_page_count)
        + u64::from(pages.purgeable_count)
}

#[cfg(not(target_os = "macos"))]
pub fn memory() -> Option<Memory> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let value = |name: &str| -> Option<u64> {
        let line = info.lines().find_map(|line| line.strip_prefix(name))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kib * 1024)
    };
    Some(Memory {
        total: value("MemTotal:")?,
        available: value("MemAvailable:")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_known() {
        let memory = memory().unwrap();
        assert!(memory.total > GIB / 4, "{memory:?}");
        assert!(memory.available > 0 && memory.available <= memory.total);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn memory_that_programs_use_is_not_available() {
        // SAFETY: an all-zero value of this plain C struct is valid.
        let mut pages: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        pages.free_count = 100;
        pages.speculative_count = 30;
        pages.external_page_count = 50;
        pages.purgeable_count = 7;
        assert_eq!(available_pages(&pages), 127);
        pages.active_count = 1000;
        pages.inactive_count = 1000;
        pages.wire_count = 1000;
        pages.internal_page_count = 1950;
        pages.compressor_page_count = 1000;
        assert_eq!(available_pages(&pages), 127);
    }
}
