//! `~/.config/entrepot/worker.toml`: how much of the machine entrepot may use.

use crate::disk::Space;
use entrepot_core::size::Size;
use eyre::{Context as _, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    max_jobs: Option<usize>,
    max_size: Option<Size>,
    min_free: Option<Size>,
    max_idle_hours: Option<u64>,
    min_free_memory: Option<Size>,
    nice: Option<i32>,
    path: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// How many commands run at the same time.
    pub max_jobs: usize,
    /// How much disk space all copies may use together.
    pub max_size: u64,
    /// Below this much free space, idle copies are deleted and no command starts.
    pub min_free: u64,
    /// Copies are deleted after this long without use.
    pub max_idle: Duration,
    /// A command waits until this much memory is available.
    pub min_free_memory: u64,
    pub nice: i32,
    /// Directories to put first on `PATH`.
    pub path: Vec<PathBuf>,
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
        let memory = memory("MemTotal").unwrap_or(0);
        Ok(Self {
            max_jobs: file.max_jobs.unwrap_or(cpus / 16).max(1),
            max_size: file.max_size.map_or((disk / 5).min(100 * GIB), |s| s.0),
            min_free: file.min_free.map_or((disk / 10).min(50 * GIB), |s| s.0),
            max_idle: Duration::from_secs(file.max_idle_hours.unwrap_or(72) * 3600),
            min_free_memory: file
                .min_free_memory
                .map_or((memory / 10).min(4 * GIB), |s| s.0),
            nice: file.nice.unwrap_or(5),
            path: file
                .path
                .into_iter()
                .map(|p| p.strip_prefix("~").map(|rest| home.join(rest)).unwrap_or(p))
                .collect(),
        })
    }

    /// Below this much free space, a running command is stopped.
    pub fn full(&self) -> u64 {
        self.min_free / 5
    }
}

/// A value from `/proc/meminfo`, in bytes.
pub fn memory(name: &str) -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find_map(|l| l.strip_prefix(name))?;
    let kib: u64 = line
        .trim_start_matches(':')
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()?;
    Some(kib * 1024)
}
