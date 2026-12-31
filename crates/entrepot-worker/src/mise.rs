//! A newer mise for projects that the worker's own one is too old for.
//!
//! ```text
//! mise/<version>/       one that was fetched
//!     bin/mise          its time says when a run last used it
//!     data/             what mise keeps for itself, except for tools
//!     run               the run that fetched it
//! mise/<run>.tmp/       one that is being fetched
//! ```
//!
//! The worker's own mise fetches it: a copy of it updates itself, so mise checks
//! the signature as it does for any update. The original is only read.

use crate::job::Job;
use crate::link::Link;
use crate::store::{Lock, Store, modified};
use entrepot_snapshot::remove_all;
use jdx_err::{Context as _, Result, bail, ensure};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long one stays that no run uses.
const UNUSED: Duration = Duration::from_secs(3 * 24 * 3600);

/// Only numbers, so that it can be the name of a directory whatever a project's
/// configuration says.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(Vec<u64>);

impl Version {
    /// None if it doesn't start with a number.
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let end = text.find(|c: char| !c.is_ascii_digit() && c != '.');
        let numbers = text[..end.unwrap_or(text.len())].split('.');
        let numbers: Option<Vec<_>> = numbers.map(|number| number.parse().ok()).collect();
        numbers.map(Self)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let numbers: Vec<_> = self.0.iter().map(u64::to_string).collect();
        write!(f, "{}", numbers.join("."))
    }
}

/// The oldest version that all of these configuration files accept, if they say
/// so. A soft minimum is only a recommendation. What can't be read here is left
/// for mise to complain about.
fn required(files: &[PathBuf]) -> Option<Version> {
    let minimum = |file: &PathBuf| {
        let table: toml::Table = toml::from_str(&fs::read_to_string(file).ok()?).ok()?;
        let minimum = table.get("min_version")?;
        Version::parse(minimum.get("hard").unwrap_or(minimum).as_str()?)
    };
    let toml = |file: &&PathBuf| file.extension() == Some(OsStr::new("toml"));
    files.iter().filter(toml).filter_map(minimum).max()
}

/// The worker's mise is too old, and there is no newer one.
#[derive(Debug)]
pub struct TooOld {
    pub required: Version,
    pub own: Version,
}

/// One that was fetched.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub version: Version,
    dir: PathBuf,
}

impl Fetched {
    fn new(store: &Store, version: Version) -> Self {
        let dir = dir(store).join(version.to_string());
        Self { version, dir }
    }

    pub fn program(&self) -> PathBuf {
        self.dir.join("bin/mise")
    }

    /// Differs from that of the same version when it was fetched at another time,
    /// since that one had other data.
    pub fn id(&self) -> String {
        let run = fs::read_to_string(self.dir.join("run")).unwrap_or_default();
        format!("{} {run}", self.version)
    }

    /// What has to be set for everything that uses it, so that a `mise` inside
    /// the command is this one too.
    ///
    /// mise points the account's shims and command wrappers to whichever mise
    /// ran last. They would break when this one is deleted, and until then they
    /// would run it for everyone. So it has its own, and shares only the tools.
    pub fn environment(&self, env: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
        let get = |name: &str| {
            let found = env.iter().rev().find(|(key, _)| key == name);
            found.map(|(_, value)| value).filter(|v| !v.is_empty())
        };
        let data = get("MISE_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
            let share = get("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| {
                Path::new(get("HOME").map_or(OsStr::new("/"), |home| home)).join(".local/share")
            });
            share.join("mise")
        });
        let shared = |name: &str, dir: &str| {
            let dir = get(name).map_or_else(|| data.join(dir).into(), OsString::clone);
            (name.into(), dir)
        };
        let mut path = self.dir.join("bin").into_os_string();
        if let Some(rest) = get("PATH") {
            path.push(":");
            path.push(rest);
        }
        vec![
            shared("MISE_INSTALLS_DIR", "installs"),
            shared("MISE_PLUGINS_DIR", "plugins"),
            ("MISE_DATA_DIR".into(), self.dir.join("data").into()),
            ("PATH".into(), path),
        ]
    }
}

/// Whether a variable that was sent with a run says how to reach the network.
/// Fetching needs those too. It gets nothing else of the run, because all
/// projects use the result. What it fetches is checked, whoever it comes from.
pub fn is_for_network(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_uppercase();
    let names = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];
    names.contains(&&*name) || name == "SSL_CERT_FILE" || name == "SSL_CERT_DIR"
}

pub fn dir(store: &Store) -> PathBuf {
    store.root.join("mise")
}

/// Held for a moment, so that none is deleted that a run has just chosen.
fn lock(store: &Store) -> PathBuf {
    store.lock_path("mise")
}

/// Held by the one that fetches.
fn fetch_lock(store: &Store) -> PathBuf {
    store.lock_path("mise.fetch")
}

/// Find out whether `own`, the worker's mise, is too old for the project whose
/// configuration is in `files`. This is quick unless it is.
pub fn too_old(
    link: &Link,
    job: &mut Job<'_>,
    own: &Path,
    files: &[PathBuf],
) -> Result<Option<TooOld>> {
    let Some(required) = required(files) else {
        return Ok(None);
    };
    let Some(own_version) = version_of(link, job, own)? else {
        return Ok(None);
    };
    if own_version >= required {
        return Ok(None);
    }
    // Not all of the files need to count, such as one for another environment.
    // Only mise knows. It does what `trust` would do, but only for this once.
    let env = job.env.clone();
    job.env
        .push(("MISE_TRUSTED_CONFIG_PATHS".into(), "/".into()));
    job.argv = [own.as_os_str(), "config".as_ref(), "ls".as_ref()]
        .map(OsStr::to_owned)
        .into();
    let accepted = job.capture(link);
    job.env = env;
    Ok((!accepted?.0).then_some(TooOld {
        required,
        own: own_version,
    }))
}

fn version_of(link: &Link, job: &mut Job<'_>, mise: &Path) -> Result<Option<Version>> {
    job.argv = vec![mise.into(), "--version".into()];
    let (ok, output) = job.capture(link)?;
    Ok(Version::parse(&output).filter(|_| ok))
}

/// Get one that is at least `needs.required`, from an earlier run or by fetching
/// it. `job` must not have anything of the project: what it fetches is for all.
pub fn get(
    store: &Store,
    link: &Link,
    job: &mut Job<'_>,
    own: &Path,
    needs: &TooOld,
) -> Result<Fetched> {
    let mut told = false;
    let _fetching = loop {
        if let Some(fetched) = find(store, &needs.required)? {
            return Ok(fetched);
        }
        if let Some(lock) = Lock::try_exclusive(&fetch_lock(store))? {
            break lock;
        }
        if !told {
            link.status("waiting for another run to fetch mise");
            told = true;
        }
        link.check()?;
        std::thread::sleep(Duration::from_millis(50));
    };
    // The other one may have finished in between.
    if let Some(fetched) = find(store, &needs.required)? {
        return Ok(fetched);
    }
    link.status(format!(
        "fetching mise {}, because the project needs it and the worker has {}",
        needs.required, needs.own
    ));
    remove_partial(store);
    // Nobody else ever uses this name, not even what is left of a run whose
    // process was killed.
    let partial = dir(store).join(format!("{}.tmp", job.id));
    let fetched = fetch(store, link, job, own, &needs.required, &partial);
    let _ = remove_all(&partial);
    fetched
}

/// The newest that a run fetched, if it is new enough.
fn find(store: &Store, required: &Version) -> Result<Option<Fetched>> {
    let _lock = Lock::exclusive(&lock(store))?;
    let found = versions(store)
        .into_iter()
        .filter(|fetched| fetched.version >= *required && fetched.program().is_file())
        .max_by(|a, b| a.version.cmp(&b.version));
    if let Some(fetched) = &found {
        File::open(fetched.program())?.set_modified(SystemTime::now())?;
    }
    Ok(found)
}

fn names(store: &Store) -> impl Iterator<Item = String> {
    let entries = fs::read_dir(dir(store)).into_iter().flatten().flatten();
    entries.filter_map(|entry| entry.file_name().into_string().ok())
}

fn versions(store: &Store) -> Vec<Fetched> {
    names(store)
        .filter_map(|name| Some((Version::parse(&name)?, name)))
        // Not one that is being fetched.
        .filter(|(version, name)| version.to_string() == *name)
        .map(|(version, _)| Fetched::new(store, version))
        .collect()
}

fn fetch(
    store: &Store,
    link: &Link,
    job: &mut Job<'_>,
    own: &Path,
    required: &Version,
    partial: &Path,
) -> Result<Fetched> {
    // The real file: a package can put a link in its place.
    let own = own.canonicalize()?;
    let mut start = [0; 2];
    File::open(&own)?.read_exact(&mut start)?;
    // A script would go on to the real mise and update that.
    ensure!(
        &start != b"#!",
        "{} is a script that starts mise, not mise itself",
        own.display()
    );
    let mise = partial.join("bin/mise");
    fs::create_dir_all(partial.join("bin"))?;
    fs::copy(&own, &mise).wrap_err("could not copy the worker's mise")?;
    fs::set_permissions(&mise, fs::Permissions::from_mode(0o755))?;

    // With a version, mise takes it however new it is. Some numbers were never
    // released. Then the newest one will do that mise takes by itself.
    let exact = required.to_string();
    let mut failure = String::new();
    for version in [Some(exact), None] {
        job.argv = vec![mise.clone().into(), "self-update".into()];
        job.argv.extend(["--yes", "--no-plugins"].map(Into::into));
        job.argv.extend(version.map(Into::into));
        let (ok, output) = job.capture(link)?;
        if ok
            && let Some(version) = version_of(link, job, &mise)?
            && version >= *required
        {
            fs::write(partial.join("run"), job.id)?;
            // Everything has to be on the disk before the name says so.
            File::open(&mise)?.sync_all()?;
            let fetched = Fetched::new(store, version);
            // One that can't be used would be in the way.
            store.discard(&fetched.dir)?;
            fs::rename(partial, &fetched.dir)?;
            return Ok(fetched);
        }
        if failure.is_empty() {
            failure = output;
        }
    }
    bail!("`mise self-update` failed:\n{}", failure.trim_end())
}

/// What was left by a process that was killed. Only call this with the lock for
/// fetching.
fn remove_partial(store: &Store) {
    for name in names(store).filter(|name| name.ends_with(".tmp")) {
        let _ = remove_all(&dir(store).join(name));
    }
}

/// Delete those that no run used for a while, and what was never finished.
pub fn tidy(store: &Store) -> Result<()> {
    if let Some(_lock) = Lock::try_exclusive(&fetch_lock(store))? {
        remove_partial(store);
    }
    let _lock = Lock::exclusive(&lock(store))?;
    for fetched in versions(store) {
        let used = modified(&fetched.program()).and_then(|time| time.elapsed().ok());
        if used.is_some_and(|age| age > UNUSED) {
            store.discard(&fetched.dir)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_are_compared_by_number() {
        assert!(version("2026.12.10") > version("2026.12.9"));
        assert!(version("2027.1.0") > version("2026.12.23"));
        assert_eq!(
            version("2026.12.22 linux-x64 (2026-12-30)"),
            version("v2026.12.22")
        );
        assert_eq!(version("2026.12.3-DEBUG").to_string(), "2026.12.3");
        for text in ["", "latest", "../2026", "2026..1", "/etc"] {
            assert_eq!(Version::parse(text), None, "{text}");
        }
    }

    #[test]
    fn the_highest_hard_minimum_counts() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for (name, text) in [
            ("a.toml", "min_version = '2026.1.2'"),
            (
                "b.toml",
                "min_version = { hard = '2026.3.0', soft = '2027.1.1' }",
            ),
            ("c.toml", "min_version = { soft = '2028.1.1' }"),
            ("d.toml", "[tools]\nmin_version = '2029.1.1'"),
            ("e.toml", "min_version = '2030.1.1'\nbroken"),
            ("mise.lock", "min_version = '2031.1.1'"),
        ] {
            fs::write(dir.path().join(name), text).unwrap();
            files.push(dir.path().join(name));
        }
        assert_eq!(required(&files), Some(version("2026.3.0")));
        assert_eq!(required(&files[2..]), None);
    }

    #[test]
    fn it_shares_tools_but_not_shims() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let fetched = Fetched::new(&store, version("2026.1.2"));
        let set = |env: &[(&str, &str)], name: &str| {
            let env: Vec<_> = env.iter().map(|(k, v)| (k.into(), v.into())).collect();
            let set = fetched.environment(&env);
            let found = set.iter().find(|(key, _)| key == name).unwrap();
            found.1.to_str().unwrap().to_owned()
        };
        let own = fetched.dir.to_str().unwrap();
        let home = [("HOME", "/home/a"), ("PATH", "/bin")];
        assert_eq!(set(&home, "PATH"), format!("{own}/bin:/bin"));
        assert_eq!(set(&home, "MISE_DATA_DIR"), format!("{own}/data"));
        let installs = "/home/a/.local/share/mise/installs";
        assert_eq!(set(&home, "MISE_INSTALLS_DIR"), installs);
        // Those that the run chose stay.
        let data = [("HOME", "/home/a"), ("MISE_DATA_DIR", "/data")];
        assert_eq!(set(&data, "MISE_INSTALLS_DIR"), "/data/installs");
        let installs = [("MISE_INSTALLS_DIR", "/tools"), ("MISE_DATA_DIR", "/data")];
        assert_eq!(set(&installs, "MISE_INSTALLS_DIR"), "/tools");
        assert_eq!(set(&installs, "MISE_PLUGINS_DIR"), "/data/plugins");
    }

    #[test]
    fn unused_ones_go_and_used_ones_stay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for name in ["2026.1.2", "2026.1.3", "abc.tmp"] {
            let bin = super::dir(&store).join(name).join("bin");
            fs::create_dir_all(&bin).unwrap();
            fs::write(bin.join("mise"), "").unwrap();
            let time = SystemTime::now() - UNUSED * 2;
            let file = File::open(bin.join("mise")).unwrap();
            file.set_modified(time).unwrap();
        }
        // The newest is used, though an older one would do.
        let found = find(&store, &version("2026.1.1")).unwrap().unwrap();
        assert_eq!(found.version, version("2026.1.3"));
        assert!(find(&store, &version("2026.1.4")).unwrap().is_none());
        // While someone fetches, that stays.
        let fetching = Lock::try_exclusive(&fetch_lock(&store)).unwrap();
        tidy(&store).unwrap();
        let mut left: Vec<_> = names(&store).collect();
        left.sort();
        assert_eq!(left, ["2026.1.3", "abc.tmp"]);
        drop(fetching);
        tidy(&store).unwrap();
        assert_eq!(names(&store).collect::<Vec<_>>(), ["2026.1.3"]);
    }
}
