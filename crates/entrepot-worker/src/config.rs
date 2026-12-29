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
pub fn memory() -> Option<Memory> {
    let total = crate::process::sysctl::<u64>(c"hw.memsize")?;
    // What `memory_pressure` prints, in percent.
    let level = crate::process::sysctl::<libc::c_int>(c"kern.memorystatus_level")?;
    let level = u64::try_from(level).ok()?.min(100);
    Some(Memory {
        total,
        available: total / 100 * level,
    })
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
}
