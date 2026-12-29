//! `~/.config/entrepot/config.toml`: which machine to use.

use entrepot_core::sh_quote;
use jdx_err::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DEFAULT_ROOT: &str = "~/.cache/entrepot";

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    worker: Option<String>,
    workers: BTreeMap<String, WorkerConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WorkerConfig {
    host: Option<String>,
    root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worker {
    pub name: String,
    /// What to give `ssh`.
    pub host: String,
    /// entrepot's directory there. `~/` is the home directory.
    pub root: String,
}

pub fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || std::env::home_dir().unwrap_or_default().join(".config"),
            PathBuf::from,
        )
        .join("entrepot/config.toml")
}

/// The worker to use: the one that was asked for, else the configured one.
pub fn worker(asked: Option<&str>) -> Result<Worker> {
    let path = path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).wrap_err_with(|| format!("could not read {}", path.display())),
    };
    choose(&text, asked, &path)
}

fn choose(text: &str, asked: Option<&str>, path: &Path) -> Result<Worker> {
    let mut file: File =
        toml::from_str(text).wrap_err_with(|| format!("{} is not valid", path.display()))?;
    let Some(name) = asked.map(str::to_owned).or(file.worker) else {
        bail!(
            "no worker is configured. Put the name of a machine that `ssh` can reach without a prompt in {}:\n\n    worker = \"oak\"",
            path.display()
        );
    };
    let config = file.workers.remove(&name).unwrap_or_default();
    let worker = Worker {
        host: config.host.unwrap_or_else(|| name.clone()),
        root: config.root.unwrap_or_else(|| DEFAULT_ROOT.into()),
        name,
    };
    ensure!(
        !worker.host.is_empty() && !worker.host.starts_with('-'),
        "`{}` is not a host name",
        worker.host
    );
    ensure!(
        worker.root.starts_with('/') || worker.root.starts_with("~/"),
        "the root of worker `{}` has to start with `/` or `~/`",
        worker.name
    );
    Ok(worker)
}

impl Worker {
    /// The root as a word for the worker's shell.
    pub(crate) fn shell_root(&self) -> String {
        match self.root.strip_prefix("~/") {
            Some(rest) => format!("\"$HOME\"/{}", sh_quote(rest)),
            None => sh_quote(&self.root),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(text: &str, asked: Option<&str>) -> Result<Worker> {
        choose(text, asked, Path::new("config.toml"))
    }

    #[test]
    fn a_name_is_enough() {
        let worker = get("worker = 'oak'", None).unwrap();
        assert_eq!((&*worker.name, &*worker.host), ("oak", "oak"));
        assert_eq!(worker.shell_root(), "\"$HOME\"/'.cache/entrepot'");
        assert_eq!(get("worker = 'oak'", Some("elm")).unwrap().host, "elm");
    }

    #[test]
    fn a_table_sets_the_rest() {
        let text = "worker = 'oak'\n[workers.oak]\nhost = 'me@oak.example'\nroot = '/data/e'";
        let worker = get(text, None).unwrap();
        assert_eq!(worker.host, "me@oak.example");
        assert_eq!(worker.shell_root(), "'/data/e'");
    }

    #[test]
    fn mistakes_are_named() {
        let error = |text, asked| format!("{:#}", get(text, asked).unwrap_err());
        assert!(error("", None).contains("no worker is configured"));
        assert!(error("wroker = 'oak'", None).contains("wroker"));
        assert!(error("", Some("-oProxyCommand=x")).contains("not a host name"));
        let relative = "worker = 'oak'\n[workers.oak]\nroot = 'x'";
        assert!(error(relative, None).contains("has to start with"));
    }
}
