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
    system: Option<System>,
}

/// What a worker runs, for commands that need a certain system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum System {
    Linux,
    Macos,
}

impl System {
    pub fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
        }
    }
}

impl std::str::FromStr for System {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        [Self::Linux, Self::Macos]
            .into_iter()
            .find(|system| system.name() == text)
            .ok_or_else(|| format!("`{text}` is neither `linux` nor `macos`"))
    }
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

fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        text => text.wrap_err_with(|| format!("could not read {}", path.display())),
    }
}

/// The worker to use: the one that was asked for, else the configured one.
pub fn worker(asked: Option<&str>) -> Result<Worker> {
    let path = path();
    choose(&read(&path)?, asked, &path)
}

/// The workers that run `system`, or only the one that was asked for.
pub fn workers(asked: Option<&str>, system: System) -> Result<Vec<Worker>> {
    let path = path();
    choose_all(&read(&path)?, asked, system, &path)
}

fn parse(text: &str, path: &Path) -> Result<File> {
    toml::from_str(text).wrap_err_with(|| format!("{} is not valid", path.display()))
}

fn choose_all(text: &str, asked: Option<&str>, system: System, path: &Path) -> Result<Vec<Worker>> {
    let file = parse(text, path)?;
    let names = file.workers.iter();
    let names = names.filter(|(name, config)| {
        config.system == Some(system) && asked.is_none_or(|asked| asked == *name)
    });
    let workers = names
        .map(|(name, _)| choose(text, Some(name), path))
        .collect::<Result<Vec<_>>>()?;
    let (which, name) = match asked {
        Some(name) => (format!("worker `{name}` isn't configured as one"), name),
        None => ("no worker is configured".to_owned(), "elm"),
    };
    ensure!(
        !workers.is_empty(),
        "{which} that runs {system}. Say so in {}:\n\n    [workers.{name}]\n    system = \"{system}\"",
        path.display(),
        system = system.name()
    );
    Ok(workers)
}

fn choose(text: &str, asked: Option<&str>, path: &Path) -> Result<Worker> {
    let mut file = parse(text, path)?;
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
    fn workers_are_found_by_their_system() {
        let text = "worker = 'oak'\n[workers.elm]\nsystem = 'macos'\n\
                    [workers.ash]\nsystem = 'macos'\nhost = 'a.example'\n[workers.oak]\nsystem = 'linux'";
        let get = |asked, system| choose_all(text, asked, system, Path::new("config.toml"));
        let hosts = |asked, system| -> Vec<_> {
            let workers = get(asked, system).unwrap().into_iter();
            workers.map(|worker| worker.host).collect()
        };
        assert_eq!(hosts(None, System::Macos), ["a.example", "elm"]);
        assert_eq!(hosts(Some("elm"), System::Macos), ["elm"]);
        assert_eq!(hosts(None, System::Linux), ["oak"]);
        let error = get(Some("oak"), System::Macos).unwrap_err().to_string();
        assert!(
            error.contains("`oak` isn't configured as one that runs macos"),
            "{error}"
        );
        let error = choose_all("", None, System::Macos, Path::new("x")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("no worker is configured that runs macos")
        );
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
