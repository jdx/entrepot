//! What to check, from `health.toml`.

use entrepot_core::size::Size;
use jdx_err::{Context as _, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The hub takes no more in one report. `report.ts` has these two as well.
const MOST_CHECKS: usize = 100;
const LONGEST_NAME: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where reports go, without the path.
    pub send_to: String,
    /// This machine's name there.
    pub machine: String,
    /// The file with the key. systemd gives the service one otherwise.
    pub key: Option<PathBuf>,
    pub updates: Option<Updates>,
    pub bootstrap_packages: Option<BootstrapPackages>,
    pub memory: Option<Memory>,
    /// By the path where the disk is mounted.
    #[serde(default)]
    pub disk: BTreeMap<PathBuf, Disk>,
    /// Services that have to run, by a name of one's own.
    #[serde(default)]
    pub service: BTreeMap<String, Service>,
    pub failed_services: Option<FailedServices>,
    /// Optional worker cache directory to read running/queued job counts from.
    pub worker: Option<Worker>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    /// Directory containing the worker's `queue/` folder (for example `~/.cache/entrepot`).
    pub dir: PathBuf,
    /// Optional slot limit shown beside running jobs.
    pub max_jobs: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Updates {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapPackages {
    pub summary: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    pub warn_below: Option<Size>,
}

/// In percent, as `df` counts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    #[serde(default = "warn_at")]
    pub warn_at: u8,
    #[serde(default = "fail_at")]
    pub fail_at: u8,
    /// Allow this disk to be mounted read-only instead of failing.
    #[serde(default)]
    pub read_only: bool,
    /// Added to the warning, such as a command that shows what fills the disk.
    pub hint: Option<String>,
}

fn warn_at() -> u8 {
    85
}

fn fail_at() -> u8 {
    92
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// systemd's or Windows's name for it, or launchd's label.
    pub unit: String,
    pub hint: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedServices {
    #[serde(default)]
    pub ignore: Vec<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("can't read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        let to = &config.send_to;
        let here = ["http://127.0.0.1:", "http://localhost:"];
        ensure!(
            to.starts_with("https://") || here.iter().any(|here| to.starts_with(here)),
            "`send_to` has to begin with `https://`"
        );
        ensure!(
            !config.machine.is_empty()
                && config.machine.len() <= 40
                && config
                    .machine
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "`machine` can only have small letters, digits and `-`"
        );
        for (path, disk) in &config.disk {
            ensure!(
                disk.warn_at <= disk.fail_at && disk.fail_at <= 100,
                "the limits of the disk {} are the wrong way round or over 100",
                path.display()
            );
        }
        if let Some(packages) = &config.bootstrap_packages {
            ensure!(
                packages.summary.is_absolute(),
                "bootstrap_packages.summary must be absolute"
            );
        }
        let count = usize::from(config.memory.is_some())
            + usize::from(config.updates.is_some())
            + usize::from(config.bootstrap_packages.is_some())
            + config.disk.len()
            + config.service.len()
            + usize::from(config.failed_services.is_some());
        ensure!(count > 0, "there is nothing to check");
        ensure!(
            count <= MOST_CHECKS,
            "there are {count} checks, but the hub takes at most {MOST_CHECKS}"
        );
        let disks = config.disk.keys().map(|path| disk_name(path));
        for name in disks.chain(config.service.keys().map(|name| service_name(name))) {
            ensure!(
                name.len() <= LONGEST_NAME && !name.contains(char::is_control),
                "the name {name:?} is longer than {LONGEST_NAME} bytes or has control characters"
            );
        }
        if let Some(worker) = &config.worker {
            ensure!(
                !worker.dir.as_os_str().is_empty(),
                "`worker.dir` can't be empty"
            );
            if let Some(max_jobs) = worker.max_jobs {
                ensure!(max_jobs > 0, "`worker.max_jobs` has to be at least 1");
            }
        }
        Ok(config)
    }
}

/// What the check is called in reports.
pub fn disk_name(path: &Path) -> String {
    format!("disk {}", path.display())
}

pub fn service_name(name: &str) -> String {
    format!("service {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "send_to = \"https://report.example.com\"\nmachine = \"oak\"\n";

    fn error(text: &str) -> String {
        format!("{:#}", Config::parse(text).unwrap_err())
    }

    #[test]
    fn reads_all_kinds() {
        let config = Config::parse(&format!(
            "{START}
            [memory]
            warn_below = \"8GiB\"
            [disk.\"/\"]
            warn_at = 80
            read_only = true
            hint = \"look\"
            [service.mine]
            unit = \"user@1000.service\"
            [failed_services]
            ignore = [\"a.service\"]
            [worker]
            dir = \"/var/cache/entrepot\"
            max_jobs = 4"
        ))
        .unwrap();
        assert_eq!(config.memory.unwrap().warn_below, Some(Size(8 << 30)));
        let disk = &config.disk[Path::new("/")];
        assert_eq!((disk.warn_at, disk.fail_at, disk.read_only), (80, 92, true));
        assert_eq!(config.service["mine"].unit, "user@1000.service");
        assert_eq!(config.failed_services.unwrap().ignore, ["a.service"]);
        let worker = config.worker.unwrap();
        assert_eq!(worker.dir, Path::new("/var/cache/entrepot"));
        assert_eq!(worker.max_jobs, Some(4));
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(error(START).contains("nothing to check"));
        assert!(error(&format!("{START}[memry]")).contains("memry"));
        let http = START.replace("https", "http");
        assert!(error(&format!("{http}[memory]")).contains("https://"));
        let name = START.replace("oak", "Oak tree");
        assert!(error(&format!("{name}[memory]")).contains("small letters"));
        let services = |count| {
            let one = |n| format!("[service.s{n}]\nunit = \"a.service\"\n");
            format!("{START}{}", (0..count).map(one).collect::<String>())
        };
        assert!(Config::parse(&services(100)).is_ok());
        let packages = format!(
            "[bootstrap_packages]\nsummary = '{}'",
            std::env::temp_dir().display()
        );
        assert!(Config::parse(&format!("{START}{packages}")).is_ok());
        assert!(error(&format!("{}{packages}", services(100))).contains("at most 100"));
        assert!(Config::parse(&format!("{START}[updates]")).is_ok());
        assert!(error(&format!("{}[updates]", services(100))).contains("at most 100"));
        assert!(error(&services(101)).contains("at most 100"));
        let long = format!("{START}[disk.\"/{}\"]", "a".repeat(200));
        assert!(error(&long).contains("longer than 200"));
        let limits = "[disk.\"/\"]\nwarn_at = 95";
        assert!(error(&format!("{START}{limits}")).contains("wrong way round"));
        let zero_jobs = "[memory]\n[worker]\ndir = \"/tmp\"\nmax_jobs = 0";
        assert!(error(&format!("{START}{zero_jobs}")).contains("at least 1"));
        let empty_dir = "[memory]\n[worker]\ndir = \"\"";
        assert!(error(&format!("{START}{empty_dir}")).contains("can't be empty"));
    }
}
