//! Taking a snapshot of a worktree, including changes that aren't committed.
//!
//! The snapshot holds the bytes on disk, not what Git would store: filters and
//! line-ending conversion would make those differ.

use crate::git::{self, IndexEntry, Repo};
use crate::tree::{self, SECOND, Stat};
use entrepot_core::protocol::GitState;
use entrepot_core::{Entry, Hash, Kind, Manifest, RelPath, write_atomic};
use eyre::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Debug, Default)]
pub struct Options {
    /// Ignored files or directories to send anyway, relative to the worktree.
    pub include: Vec<PathBuf>,
    /// Where to remember the hashes of files that haven't changed.
    pub cache: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Snapshot {
    pub repo: Repo,
    pub manifest: Manifest,
    pub git: GitState,
    /// What is in the worktree but not in the snapshot, directories with a
    /// trailing slash.
    pub left_out: Vec<String>,
}

/// The worktree kept changing while the snapshot was taken.
#[derive(Debug)]
pub struct Unstable(pub String);

impl fmt::Display for Unstable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the worktree keeps changing, so there is no fixed state to send (last change: `{}`)",
            self.0
        )
    }
}

impl std::error::Error for Unstable {}

const ATTEMPTS: u32 = 6;

/// On many systems, file times move in steps of up to 10 ms. Two changes within
/// one step look like one, so a file must be older than that to be compared.
const CLOCK_STEP: Duration = Duration::from_millis(20);

/// Take a snapshot in which every file had its content at the same moment.
///
/// It lists the worktree, reads it and lists it again. When nothing differs,
/// nothing changed in between; otherwise it starts over.
pub fn take(dir: &Path, options: &Options) -> Result<Snapshot> {
    let repo = Repo::find(dir)?;
    let mut hashes = HashCache::load(options.cache.as_deref());
    let mut before = Listing::read(&repo, options)?;
    let mut changed = String::new();
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(50 << attempt));
            before = Listing::read(&repo, options)?;
        }
        if before.just_changed().is_some() {
            std::thread::sleep(CLOCK_STEP);
            before = Listing::read(&repo, options)?;
            if let Some(path) = before.just_changed() {
                changed = path;
                continue;
            }
        }
        let state = repo.state(before.index.clone())?;
        let entries = match hash_files(&repo.root, &before, &mut hashes)? {
            Ok(entries) => entries,
            Err(path) => {
                changed = path;
                continue;
            }
        };
        let after = Listing::read(&repo, options)?;
        if let Some(path) = before.first_difference(&after) {
            changed = path;
            continue;
        }
        if repo.state(after.index)? != state {
            changed = "the Git repository".into();
            continue;
        }
        if let Some(cache) = &options.cache {
            hashes.save(cache, &before);
        }
        let left_out = left_out(&repo, options, before)?;
        return Ok(Snapshot {
            manifest: Manifest::new(entries)?,
            git: state,
            left_out,
            repo,
        });
    }
    Err(Unstable(changed).into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    File(Stat),
    Symlink(Vec<u8>),
    Dir,
}

/// Everything that belongs in the snapshot, without file contents.
#[derive(Debug, Default)]
struct Listing {
    found: BTreeMap<RelPath, Found>,
    index: Vec<u8>,
    skipped: Vec<String>,
    /// Submodules that are checked out.
    submodules: Vec<RelPath>,
    /// When this listing was complete. Files are read after that.
    finished: i64,
}

impl Listing {
    fn read(repo: &Repo, options: &Options) -> Result<Self> {
        let mut listing = Self {
            index: git::index(|| repo.git())?,
            ..Self::default()
        };
        let untracked = git::stdout(repo.git().args(LIST_UNTRACKED))?;
        let mut parents = HashMap::new();
        let index = std::mem::take(&mut listing.index);
        listing.add_repo(&repo.root, b"", &index, &untracked, &mut parents)?;
        listing.index = index;
        for include in &options.include {
            listing.include(&repo.root, include, &mut parents)?;
        }
        listing.finished = tree::now();
        Ok(listing)
    }

    fn add_repo(
        &mut self,
        root: &Path,
        prefix: &[u8],
        index: &[u8],
        untracked: &[u8],
        parents: &mut HashMap<PathBuf, bool>,
    ) -> Result<()> {
        for entry in IndexEntry::all(index) {
            let path = [prefix, entry.path].concat();
            if entry.is_submodule() {
                self.add_submodule(root, path, parents)?;
            } else {
                self.add(root, path, true, parents)?;
            }
        }
        for path in git::split_nul(untracked) {
            let path = [prefix, path].concat();
            if path.ends_with(b"/") {
                // Another repository inside this one. Git doesn't look inside,
                // and it can be large: a worktree of this same project.
                self.skipped.push(String::from_utf8_lossy(&path).into());
            } else {
                self.add(root, path, false, parents)?;
            }
        }
        Ok(())
    }

    fn add_submodule(
        &mut self,
        root: &Path,
        path: Vec<u8>,
        parents: &mut HashMap<PathBuf, bool>,
    ) -> Result<()> {
        let rel = RelPath::new(path.clone())?;
        let dir = root.join(rel.as_path());
        if !below_real_dirs(root, &rel, parents)? || !tree::lstat(&dir)?.is_some_and(|m| m.is_dir())
        {
            return Ok(());
        }
        self.found.insert(rel.clone(), Found::Dir);
        if tree::lstat(&dir.join(".git"))?.is_some() {
            self.submodules.push(rel);
            let index = git::stdout(git::command(&dir).args(git::LIST_INDEX))?;
            let untracked = git::stdout(git::command(&dir).args(LIST_UNTRACKED))?;
            let prefix = [path.as_slice(), b"/"].concat();
            self.add_repo(root, &prefix, &index, &untracked, parents)?;
        }
        Ok(())
    }

    fn add(
        &mut self,
        root: &Path,
        path: Vec<u8>,
        tracked: bool,
        parents: &mut HashMap<PathBuf, bool>,
    ) -> Result<()> {
        let rel = RelPath::new(path)?;
        // Git treats a tracked file behind a link as deleted.
        if !below_real_dirs(root, &rel, parents)? {
            return Ok(());
        }
        let full = root.join(rel.as_path());
        let Some(meta) = tree::lstat(&full)? else {
            return Ok(());
        };
        let kind = meta.file_type();
        if kind.is_file() {
            self.found.insert(rel, Found::File(Stat::of(&meta)));
        } else if kind.is_symlink() {
            let target = match fs::read_link(&full) {
                Ok(target) => target,
                // Gone or replaced since: the second listing will differ.
                Err(e) if replaced(&e) || e.kind() == std::io::ErrorKind::InvalidInput => {
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            };
            if !tracked && target.is_absolute() {
                // It names a place on this machine, such as a build directory
                // that a tool keeps elsewhere.
                self.skipped.push(rel.to_string());
            } else {
                self.found
                    .insert(rel, Found::Symlink(target.as_os_str().as_bytes().to_vec()));
            }
        } else if !kind.is_dir() {
            self.skipped.push(rel.to_string());
        }
        Ok(())
    }

    fn include(
        &mut self,
        root: &Path,
        path: &Path,
        parents: &mut HashMap<PathBuf, bool>,
    ) -> Result<()> {
        let full = root.join(path);
        let Some(meta) = tree::lstat(&full)? else {
            bail!("--include {}: there is no such file", path.display());
        };
        if !meta.is_dir() {
            return self.add(root, path.as_os_str().as_bytes().to_vec(), true, parents);
        }
        for entry in fs::read_dir(&full)? {
            let name = entry?.file_name();
            if name != ".git" {
                self.include(root, &path.join(name), parents)?;
            }
        }
        Ok(())
    }

    /// A file that could change while it is read without getting another time.
    /// One from the future can't: the next change gives it the present time.
    fn just_changed(&self) -> Option<String> {
        let step = CLOCK_STEP.as_nanos();
        self.found
            .iter()
            .find(|(_, found)| {
                matches!(found, Found::File(stat) if u128::from(self.finished.abs_diff(stat.ctime)) < step)
            })
            .map(|(path, _)| path.to_string())
    }

    fn first_difference(&self, other: &Self) -> Option<String> {
        if self.index != other.index {
            return Some("the Git index".into());
        }
        self.found
            .iter()
            .find(|(path, found)| other.found.get(path) != Some(found))
            .map(|(path, _)| path)
            .or_else(|| other.found.keys().find(|p| !self.found.contains_key(p)))
            .map(ToString::to_string)
            // Those of the first listing are the ones that get named.
            .or_else(|| {
                let (a, b) = (&self.skipped, &other.skipped);
                a.iter()
                    .find(|path| !b.contains(path))
                    .or_else(|| b.iter().find(|path| !a.contains(path)))
                    .cloned()
            })
    }
}

const LIST_UNTRACKED: [&str; 4] = ["ls-files", "--others", "--exclude-standard", "-z"];

fn below_real_dirs(
    root: &Path,
    path: &RelPath,
    known: &mut HashMap<PathBuf, bool>,
) -> Result<bool> {
    for parent in path.parents() {
        let real = match known.get(parent) {
            Some(real) => *real,
            None => {
                let real = tree::lstat(&root.join(parent))?.is_some_and(|m| m.is_dir());
                known.insert(parent.to_owned(), real);
                real
            }
        };
        if !real {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Name what is ignored, here and in submodules.
fn left_out(repo: &Repo, options: &Options, listing: Listing) -> Result<Vec<String>> {
    let mut left_out = listing.skipped;
    let mut add = |status: &[u8], prefix: &[u8]| {
        for path in git::split_nul(status).filter_map(|line| line.strip_prefix(b"!! ")) {
            let path = [prefix, path].concat();
            let bare = git::path(path.strip_suffix(b"/").unwrap_or(&path).to_vec());
            if !options.include.iter().any(|i| bare.starts_with(i)) {
                left_out.push(String::from_utf8_lossy(&path).into());
            }
        }
    };
    let tells_case_apart = tells_case_apart(&repo.root)?;
    let mut list = |git: &dyn Fn() -> Command, prefix: &[u8]| -> Result<()> {
        add(&git::stdout(git().args(LIST_IGNORED))?, prefix);
        if tells_case_apart {
            for path in hidden_by_case(git)? {
                add(&[b"!! ", path.as_slice()].concat(), prefix);
            }
        }
        Ok(())
    };
    list(&|| repo.git(), b"")?;
    for module in listing.submodules {
        let dir = repo.root.join(module.as_path());
        let prefix = [module.as_bytes(), b"/"].concat();
        list(&|| git::command(&dir), &prefix)?;
    }
    left_out.sort();
    left_out.dedup();
    Ok(left_out)
}

/// Whether names that differ only in case are different files in a worktree.
/// Every worktree has a `.git`.
fn tells_case_apart(root: &Path) -> Result<bool> {
    let id = |name| -> Result<_> {
        Ok(tree::lstat(&root.join(name))?.map(|meta| (meta.dev(), meta.ino())))
    };
    let git = id(".git")?;
    Ok(git.is_none() || git != id(".GIT")?)
}

/// `core.ignorecase` is for filesystems that don't tell `a` from `A`. Elsewhere
/// it keeps Git from listing one of them.
fn hidden_by_case(git: &dyn Fn() -> Command) -> Result<Vec<Vec<u8>>> {
    let setting = ["config", "--type=bool", "--get", "core.ignorecase"];
    if git::output(git().args(setting))?.stdout != b"true\n" {
        return Ok(vec![]);
    }
    let listed = git::stdout(git().args(LIST_UNTRACKED))?;
    let listed: HashSet<_> = git::split_nul(&listed).collect();
    let all = ["-c", "core.ignorecase=false"];
    let all = git::stdout(git().args(all).args(LIST_UNTRACKED))?;
    Ok(git::split_nul(&all)
        .filter(|path| !listed.contains(path))
        .map(<[u8]>::to_vec)
        .collect())
}

/// `git ls-files --ignored` can't do this: it either misses ignored files in
/// directories that are untracked, or lists every file of a build directory.
const LIST_IGNORED: [&str; 7] = [
    "status",
    "--porcelain",
    "-z",
    "--ignored=matching",
    "--untracked-files=all",
    "--ignore-submodules=all",
    // The old name of a renamed file would be an entry of its own.
    "--no-renames",
];

/// Hash every file, or return the path of one that changed since it was listed.
fn hash_files(
    root: &Path,
    listing: &Listing,
    hashes: &mut HashCache,
) -> Result<Result<Vec<Entry>, String>> {
    let to_read: Vec<_> = listing
        .found
        .iter()
        .filter_map(|(path, found)| match found {
            Found::File(stat) if hashes.get(path, stat).is_none() => Some((path, stat)),
            _ => None,
        })
        .collect();
    let next = AtomicUsize::new(0);
    let done = Mutex::new((Vec::new(), None));
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
        .min(to_read.len());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some((path, stat)) = to_read.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = hash_file(&root.join(path.as_path()), stat)
                        .wrap_err_with(|| format!("could not read `{path}`"));
                    let mut done = done.lock().unwrap();
                    match result {
                        Ok(Some(hash)) => done.0.push(((*path).clone(), **stat, hash)),
                        Ok(None) => done.1 = Some(Ok(path.to_string())),
                        Err(e) => done.1 = Some(Err(e)),
                    }
                    if done.1.is_some() {
                        next.store(to_read.len(), Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let (read, stopped) = done.into_inner().unwrap();
    for (path, stat, hash) in read {
        hashes.files.insert(path, (stat, hash));
    }
    match stopped {
        Some(Ok(path)) => return Ok(Err(path)),
        Some(Err(e)) => return Err(e),
        None => {}
    }
    let entries = listing
        .found
        .iter()
        .map(|(path, found)| Entry {
            path: path.clone(),
            kind: match found {
                Found::File(stat) => Kind::File {
                    hash: hashes.get(path, stat).expect("just hashed"),
                    size: stat.size,
                    mode: stat.permissions(),
                },
                Found::Symlink(target) => Kind::Symlink {
                    target: target.clone(),
                },
                Found::Dir => Kind::Dir,
            },
        })
        .collect();
    Ok(Ok(entries))
}

/// Whether opening a path failed because it, or a directory above it, was
/// deleted or replaced. The numbers are what Linux and macOS say about a socket.
fn replaced(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory)
        || matches!(e.raw_os_error(), Some(libc::ENXIO | libc::EOPNOTSUPP))
}

/// None when the file is no longer the one that `stat` describes.
fn hash_file(path: &Path, stat: &Stat) -> Result<Option<Hash>> {
    let mut file = match tree::open(path) {
        Ok(file) => file,
        Err(e) if replaced(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // It can be a directory by now, which can't be read.
    if Stat::of(&file.metadata()?) != *stat {
        return Ok(None);
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut file)?;
    let same = Stat::of(&file.metadata()?) == *stat;
    Ok(same.then(|| Hash(*hasher.finalize().as_bytes())))
}

/// Hashes from earlier snapshots, trusted while the file's [`Stat`] is the same.
#[derive(Debug, Default, Serialize, Deserialize)]
struct HashCache {
    files: HashMap<RelPath, (Stat, Hash)>,
}

impl HashCache {
    fn load(path: Option<&Path>) -> Self {
        path.and_then(|path| fs::read(path).ok())
            .and_then(|bytes| postcard::from_bytes(&bytes).ok())
            .unwrap_or_default()
    }

    fn get(&self, path: &RelPath, stat: &Stat) -> Option<Hash> {
        self.files
            .get(path)
            .filter(|(known, _)| known == stat)
            .map(|(_, hash)| *hash)
    }

    /// Losing the cache only costs time, so errors are ignored.
    fn save(mut self, path: &Path, listing: &Listing) {
        // Two writes within one tick of the filesystem's clock leave the same
        // times, so a file changed just now could change again unnoticed.
        let settled = tree::now() - 2 * SECOND;
        self.files.retain(|path, (stat, _)| {
            stat.ctime < settled && listing.found.get(path) == Some(&Found::File(*stat))
        });
        if let Ok(bytes) = postcard::to_stdvec(&self) {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = write_atomic(path, &bytes);
        }
    }
}

/// Open a file of the snapshot to send it. None when it changed since, by its
/// size; the receiver checks the hash.
pub fn open(root: &Path, path: &RelPath, size: u64) -> Result<Option<File>> {
    match tree::open(&root.join(path.as_path())) {
        Ok(file) => {
            let meta = file.metadata()?;
            Ok((meta.is_file() && meta.size() == size).then_some(file))
        }
        Err(e) if replaced(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(path: &Path) -> Stat {
        Stat::of(&fs::symlink_metadata(path).unwrap())
    }

    #[test]
    fn a_file_that_was_replaced_is_a_change_and_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        fs::write(&file, "x").unwrap();
        let was = stat(&file);
        assert!(hash_file(&file, &was).unwrap().is_some());
        assert_eq!(hash_file(&file.join("below"), &was).unwrap(), None);
        fs::remove_file(&file).unwrap();
        assert_eq!(hash_file(&file, &was).unwrap(), None);
        fs::create_dir(&file).unwrap();
        assert_eq!(hash_file(&file, &was).unwrap(), None);
        // Opening this waits for a writer, and nobody is going to write.
        fs::remove_dir(&file).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&file).status();
        assert!(made.unwrap().success());
        assert_eq!(hash_file(&file, &was).unwrap(), None);
        assert!(
            open(dir.path(), &RelPath::new("a").unwrap(), 1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_file_that_changed_during_a_slow_listing_is_not_from_the_future() {
        // Git runs this script while it lists the files.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir(&root).unwrap();
        let script = dir.path().join("slow");
        fs::write(&script, "#!/bin/sh\nsleep 0.06\necho late >late\nexit 1\n").unwrap();
        fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let git = |args: &[&str]| git::stdout(git::plain(&root).args(args)).unwrap();
        git(&["init", "-q"]);
        fs::write(root.join("late"), "early").unwrap();
        git(&["add", "late"]);
        git(&["config", "core.fsmonitor", script.to_str().unwrap()]);
        let listing = Listing::read(&Repo::find(&root).unwrap(), &Options::default()).unwrap();
        assert_eq!(fs::read_to_string(root.join("late")).unwrap(), "late\n");
        // Else it would seem to be from the future, and safe to read.
        assert!(listing.finished >= stat(&root.join("late")).ctime);
    }

    #[test]
    fn a_file_that_changed_a_moment_ago_has_to_wait() {
        let now = 1_000 * SECOND;
        let listing = |ctime| Listing {
            finished: now,
            found: BTreeMap::from([(
                RelPath::new("a").unwrap(),
                Found::File(Stat {
                    ctime,
                    ..Stat::default()
                }),
            )]),
            ..Listing::default()
        };
        assert_eq!(listing(now).just_changed().as_deref(), Some("a"));
        assert!(listing(now - 10_000_000).just_changed().is_some());
        assert!(listing(now + 1_000_000).just_changed().is_some());
        assert!(listing(now - 30_000_000).just_changed().is_none());
        assert!(listing(now + SECOND).just_changed().is_none());
    }
}
