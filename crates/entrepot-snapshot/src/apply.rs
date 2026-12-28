//! Turning a copy into exactly what a snapshot describes.
//!
//! A mistake here lets a check pass on code that isn't there, so nothing is
//! taken on trust: a file counts as unchanged only while the filesystem says
//! that nobody touched it, and new content is hashed as it is written.
//!
//! Files that don't change keep their modification times, so build tools do no
//! work for them. A file that does change gets the time it was written *here*,
//! never the time from the other machine: a build that started here after the
//! edit was made there would otherwise look newer than the edit.

use crate::git::{self, IndexEntry};
use crate::tree::{self, Stat, lstat, remove_all};
use entrepot_core::protocol::GitState;
use entrepot_core::{Entry, Hash, Kind, Manifest, RelPath, write_atomic};
use eyre::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A copy of a worktree and what entrepot knows about it.
#[derive(Debug, Clone)]
pub struct CopyDir {
    pub dir: PathBuf,
    /// The name of the worktree's directory inside `dir`.
    pub name: String,
}

impl CopyDir {
    pub fn tree(&self) -> PathBuf {
        self.dir.join(&self.name)
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    /// An empty repository used to ask Git which files it wouldn't ignore.
    fn scan(&self) -> PathBuf {
        self.dir.join("scan.git")
    }

    fn incoming(&self) -> PathBuf {
        self.dir.join("incoming")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    pub written: u64,
    pub deleted: u64,
}

/// The content of a file that was sent is missing or damaged. Sending the
/// snapshot again repairs it.
#[derive(Debug)]
pub struct BadContent;

impl std::fmt::Display for BadContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "its content on the worker is missing or damaged; run the command again to send it again"
        )
    }
}

impl std::error::Error for BadContent {}

const STATE_VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: u32,
    files: Vec<(Entry, Stat)>,
    /// The latest time any file here got, or a command may have seen.
    latest: i64,
}

/// Where file contents and Git objects come from.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// A directory with a file for each content, named by its hash.
    pub blobs: &'a Path,
    /// A repository with every object in [`GitState::tips`].
    pub objects: &'a Path,
}

/// Make the copy equal to the snapshot. Ignored files that commands left there,
/// such as build output, stay. Safe to interrupt and run again.
pub fn apply(
    copy: &CopyDir,
    manifest: &Manifest,
    git: &GitState,
    source: Source<'_>,
    keep_going: &dyn Fn() -> Result<()>,
) -> Result<Applied> {
    let root = copy.tree();
    let mut writer = Writer {
        root: &root,
        incoming: copy.incoming(),
        blobs: source.blobs,
        real_dirs: HashSet::new(),
        applied: Applied::default(),
        latest: 0,
        behind: false,
    };
    writer.make_root()?;
    let old = load_state(copy);
    writer.latest = old.latest;
    writer.behind = tree::now() <= old.latest;
    let known: HashMap<&RelPath, &(Entry, Stat)> =
        old.files.iter().map(|f| (&f.0.path, f)).collect();

    for (entry, _) in &old.files {
        if manifest.get(entry.path.as_bytes()).is_none() {
            writer.delete(&entry.path)?;
        }
    }
    let mut files = Vec::with_capacity(manifest.entries().len());
    for entry in manifest.entries() {
        keep_going()?;
        let stat = writer
            .place(entry, known.get(&entry.path).copied())
            .wrap_err_with(|| format!("could not write `{}`", entry.path))?;
        files.push((entry.clone(), stat));
    }
    prepare_scan(copy, &git.excludes)?;
    remove_extra(copy, manifest, &mut writer)?;
    keep_going()?;
    reset_git(&root, git, source.objects)?;

    let applied = writer.applied;
    if applied.written > 0 {
        // The command's own files must not get the same time as these.
        std::thread::sleep(Duration::from_millis(10));
    }
    let state = State {
        version: STATE_VERSION,
        files,
        latest: writer.latest.max(tree::now()),
    };
    write_atomic(&copy.state(), &postcard::to_stdvec(&state)?)?;
    Ok(applied)
}

/// Note that a command just finished in the copy, so that files written later
/// get later times even when the clock is set back.
pub fn finished(copy: &CopyDir) -> Result<()> {
    let mut state = load_state(copy);
    if state.version == STATE_VERSION {
        state.latest = state.latest.max(tree::now());
        write_atomic(&copy.state(), &postcard::to_stdvec(&state)?)?;
    }
    Ok(())
}

fn load_state(copy: &CopyDir) -> State {
    fs::read(copy.state())
        .ok()
        .and_then(|bytes| postcard::from_bytes::<State>(&bytes).ok())
        .filter(|state| state.version == STATE_VERSION)
        .unwrap_or_default()
}

struct Writer<'a> {
    root: &'a Path,
    incoming: PathBuf,
    blobs: &'a Path,
    /// Directories known to be directories and not links to elsewhere.
    real_dirs: HashSet<PathBuf>,
    applied: Applied,
    latest: i64,
    /// The clock is behind times already in use, so they have to be set.
    behind: bool,
}

impl Writer<'_> {
    fn make_root(&self) -> Result<()> {
        if lstat(self.root)?.is_some_and(|m| !m.is_dir()) {
            remove_all(self.root)?;
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(self.root)
            .wrap_err("could not create the copy")
    }

    /// Whether all directories above `path` are real, so that using the path
    /// can't reach outside the copy.
    fn reachable(&mut self, path: &RelPath) -> Result<bool> {
        for parent in path.parents() {
            if self.real_dirs.contains(parent) {
                continue;
            }
            if !lstat(&self.root.join(parent))?.is_some_and(|m| m.is_dir()) {
                return Ok(false);
            }
            self.real_dirs.insert(parent.to_owned());
        }
        Ok(true)
    }

    fn make_parents(&mut self, path: &RelPath) -> Result<()> {
        for parent in path.parents() {
            if !self.real_dirs.contains(parent) {
                self.make_dir(parent)?;
            }
        }
        Ok(())
    }

    fn make_dir(&mut self, dir: &Path) -> Result<()> {
        let full = self.root.join(dir);
        match lstat(&full)? {
            Some(meta) if meta.is_dir() => {}
            found => {
                if found.is_some() {
                    fs::remove_file(&full)?;
                }
                fs::create_dir(&full)?;
            }
        }
        self.real_dirs.insert(dir.to_owned());
        Ok(())
    }

    /// Delete a file and then the directories it leaves empty.
    fn delete(&mut self, path: &RelPath) -> Result<()> {
        if !self.reachable(path)? {
            return Ok(());
        }
        let full = self.root.join(path.as_path());
        match lstat(&full)? {
            None => {}
            Some(meta) if meta.is_dir() => {
                // Something else was put there: `remove_extra` decides.
                if fs::remove_dir(&full).is_ok() {
                    self.real_dirs.remove(path.as_path());
                }
            }
            Some(_) => {
                fs::remove_file(&full)
                    .or_else(|_| remove_all(&full))
                    .wrap_err_with(|| format!("could not delete `{path}`"))?;
                self.applied.deleted += 1;
            }
        }
        self.prune_above(path);
        Ok(())
    }

    fn prune_above(&mut self, path: &RelPath) {
        let parents: Vec<_> = path.parents().map(Path::to_owned).collect();
        for parent in parents.iter().rev() {
            if fs::remove_dir(self.root.join(parent)).is_err() {
                break;
            }
            self.real_dirs.remove(parent);
        }
    }

    fn place(&mut self, entry: &Entry, known: Option<&(Entry, Stat)>) -> Result<Stat> {
        let full = self.root.join(entry.path.as_path());
        if self.reachable(&entry.path)?
            && let Some(meta) = lstat(&full)?
        {
            let stat = Stat::of(&meta);
            if let Some((old, old_stat)) = known
                && *old == *entry
                && *old_stat == stat
            {
                return Ok(stat);
            }
            if self.already_right(entry, &full, &meta)? {
                return Ok(Stat::of(&fs::symlink_metadata(&full)?));
            }
            remove_unless_file(&full, &meta)?;
            self.real_dirs
                .retain(|dir| !dir.starts_with(entry.path.as_path()));
        }
        self.make_parents(&entry.path)?;
        match &entry.kind {
            Kind::Dir => self.make_dir(entry.path.as_path())?,
            Kind::Symlink { target } => {
                remove_all(&full)?;
                symlink(OsStr::from_bytes(target), &full)?;
                self.applied.written += 1;
            }
            Kind::File { hash, size, mode } => {
                self.write(hash, *size, *mode)?;
                fs::rename(&self.incoming, &full)?;
                self.applied.written += 1;
            }
        }
        Ok(Stat::of(&fs::symlink_metadata(&full)?))
    }

    /// Whether what is there already has the right content, so that its
    /// modification time can stay. A wrong mode is put right on the way.
    fn already_right(&self, entry: &Entry, full: &Path, meta: &fs::Metadata) -> Result<bool> {
        Ok(match &entry.kind {
            Kind::Dir => meta.is_dir(),
            Kind::Symlink { target } => {
                meta.is_symlink() && fs::read_link(full)?.as_os_str().as_bytes() == target
            }
            Kind::File { hash, size, mode } => {
                if !meta.is_file() || meta.len() != *size {
                    return Ok(false);
                }
                let Ok(mut file) = File::open(full) else {
                    return Ok(false);
                };
                let mut hasher = blake3::Hasher::new();
                hasher.update_reader(&mut file)?;
                if Hash(*hasher.finalize().as_bytes()) != *hash {
                    return Ok(false);
                }
                if Stat::of(meta).permissions() != *mode {
                    file.set_permissions(fs::Permissions::from_mode(*mode))?;
                }
                true
            }
        })
    }

    fn write(&mut self, hash: &Hash, size: u64, mode: u32) -> Result<()> {
        remove_all(&self.incoming)?;
        let blob = self.blobs.join(hash.hex());
        let mut from = match File::open(&blob) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(BadContent.into()),
            other => other?,
        };
        let mut to = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.incoming)?;
        let mut hasher = blake3::Hasher::new();
        let mut written = 0;
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let n = match from.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            hasher.update(&buffer[..n]);
            to.write_all(&buffer[..n])?;
            written += n as u64;
        }
        if Hash(*hasher.finalize().as_bytes()) != *hash || written != size {
            let _ = fs::remove_file(&blob);
            return Err(BadContent.into());
        }
        to.set_permissions(fs::Permissions::from_mode(mode))?;
        if self.behind {
            self.latest += 1_000_000;
            let since = Duration::from_nanos(self.latest.unsigned_abs());
            to.set_modified(std::time::UNIX_EPOCH + since)?;
        }
        Ok(())
    }
}

/// Renaming over a file replaces it, so only other things have to go first.
fn remove_unless_file(full: &Path, meta: &fs::Metadata) -> io::Result<()> {
    if meta.is_file() {
        return Ok(());
    }
    remove_all(full)
}

/// Create the empty repository for [`list`], with the snapshot's ignore rules.
fn prepare_scan(copy: &CopyDir, excludes: &[u8]) -> Result<()> {
    let scan = copy.scan();
    for dir in ["objects", "refs", "info"] {
        fs::create_dir_all(scan.join(dir))?;
    }
    fs::write(scan.join("HEAD"), "ref: refs/heads/none\n")?;
    fs::write(
        scan.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\texcludesFile = /dev/null\n",
    )?;
    fs::write(scan.join("info/exclude"), excludes)?;
    Ok(())
}

/// List files in the copy with Git's ignore rules. The repository it asks has
/// no files of its own, so everything counts as untracked.
fn list(copy: &CopyDir, args: &[&str]) -> Result<Vec<u8>> {
    git::stdout(
        git::plain(&copy.tree())
            .env("GIT_DIR", copy.scan())
            .env("GIT_WORK_TREE", copy.tree())
            .args(["ls-files", "--others", "--exclude-standard", "-z"])
            .args(args),
    )
}

/// Delete files that aren't in the snapshot and that Git doesn't ignore: left
/// by a command, or by a worktree that used this copy before.
fn remove_extra(copy: &CopyDir, manifest: &Manifest, writer: &mut Writer<'_>) -> Result<()> {
    // A repository made inside the copy hides its files from the listing until
    // its `.git` is gone, so look again after removing one.
    for _ in 0..100 {
        let mut again = false;
        for path in git::split_nul(&list(copy, &[])?) {
            if let Some(dir) = path.strip_suffix(b"/") {
                let rel = RelPath::new(dir)?;
                if manifest.has_below(dir) || manifest.get(dir).is_some() {
                    remove_all(&copy.tree().join(rel.as_path()).join(".git"))?;
                    again = true;
                } else {
                    remove_all(&copy.tree().join(rel.as_path()))?;
                    writer.prune_above(&rel);
                }
                writer.applied.deleted += 1;
            } else if manifest.get(path).is_none() {
                let rel = RelPath::new(path)?;
                writer.delete(&rel)?;
            }
        }
        if !again {
            return Ok(());
        }
    }
    bail!("could not clear the repositories that a command left in the copy")
}

/// Prepare a copy for another worktree of the same project: delete ignored
/// files, except directories marked as caches, such as Cargo's `target`.
///
/// Those keep the build fast and are checked by the tool that made them. Other
/// ignored files belong to the worktree that made them.
pub fn hand_over(copy: &CopyDir) -> Result<()> {
    if !copy.scan().is_dir() || lstat(&copy.tree())?.is_none() {
        return remove_all(&copy.tree()).wrap_err("could not clear the copy");
    }
    let ignored = list(copy, &["--ignored", "--directory"])?;
    for path in git::split_nul(&ignored) {
        let path = path.strip_suffix(b"/").unwrap_or(path);
        let full = copy.tree().join(RelPath::new(path)?.as_path());
        if !is_cache(&full) {
            remove_all(&full)?;
        }
    }
    Ok(())
}

/// <https://bford.info/cachedir/>
fn is_cache(dir: &Path) -> bool {
    lstat(dir).ok().flatten().is_some_and(|m| m.is_dir())
        && fs::read(dir.join("CACHEDIR.TAG"))
            .is_ok_and(|tag| tag.starts_with(b"Signature: 8a477f597d28d172789f06886806bc55"))
}

/// Give the copy a `.git` in which HEAD, the reachable tags and the index are
/// the snapshot's, and nothing else is left from before.
fn reset_git(root: &Path, git: &GitState, objects: &Path) -> Result<()> {
    let dir = root.join(".git");
    if lstat(&dir)?.is_some_and(|m| !m.is_dir()) {
        remove_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if entry.file_name() != "index" && entry.file_name() != "objects" {
            remove_all(&entry.path())?;
        }
    }
    for sub in [
        "objects/info",
        "objects/pack",
        "refs/heads",
        "refs/tags",
        "info",
    ] {
        fs::create_dir_all(dir.join(sub))?;
    }
    ensure!(
        ["sha1", "sha256"].contains(&git.object_format.as_str()),
        "entrepot doesn't know Git's `{}` object format",
        git.object_format
    );
    let mut config = String::from("[core]\n\tbare = false\n\tlogallrefupdates = true\n");
    if git.object_format == "sha1" {
        config += "\trepositoryformatversion = 0\n";
    } else {
        config += &format!(
            "\trepositoryformatversion = 1\n[extensions]\n\tobjectFormat = {}\n[core]\n",
            git.object_format
        );
    }
    for (name, value) in &git.config {
        if let Some(name) = name.strip_prefix("core.") {
            let plain = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric());
            ensure!(
                plain(name) && plain(value),
                "unexpected Git setting `{name}`"
            );
            config += &format!("\t{name} = {value}\n");
        }
    }
    fs::write(dir.join("config"), config)?;
    fs::write(dir.join("info/exclude"), &git.excludes)?;
    fs::write(
        dir.join("objects/info/alternates"),
        [objects.join("objects").as_os_str().as_bytes(), b"\n"].concat(),
    )?;
    if !git.shallow.is_empty() {
        fs::write(dir.join("shallow"), &git.shallow)?;
    }

    let mut refs: Vec<(&str, &str)> = git
        .tags
        .iter()
        .map(|(object, name)| (name.as_str(), object.as_str()))
        .collect();
    if let (Some(branch), Some(commit)) = (&git.branch, &git.commit) {
        refs.push((branch, commit));
    }
    refs.sort_unstable();
    let mut packed = String::from("# pack-refs with: sorted \n");
    for (name, object) in refs {
        ensure!(
            name.starts_with("refs/") && !name.contains(char::is_whitespace),
            "unexpected ref name `{name}`"
        );
        packed += &format!("{object} {name}\n");
    }
    fs::write(dir.join("packed-refs"), packed)?;
    let head = match (&git.branch, &git.commit) {
        (Some(branch), _) => format!("ref: {branch}\n"),
        (None, Some(commit)) => format!("{commit}\n"),
        (None, None) => bail!("HEAD is neither a branch nor a commit"),
    };
    fs::write(dir.join("HEAD"), head)?;
    reset_index(root, &dir, &git.index)
}

fn reset_index(root: &Path, dir: &Path, wanted: &[u8]) -> Result<()> {
    let mut current = git::stdout(git::plain(root).args(git::LIST_INDEX)).unwrap_or_else(|_| {
        // Damaged by whatever ran here before.
        let _ = remove_all(&dir.join("index"));
        Vec::new()
    });
    // Replacing only what differs keeps what Git knows about the other files,
    // so it doesn't have to read them all again.
    for attempt in 0..2 {
        if current == wanted {
            break;
        }
        if attempt > 0 {
            remove_all(&dir.join("index"))?;
            current.clear();
        }
        set_index(root, &current, wanted)?;
        current = git::stdout(git::plain(root).args(git::LIST_INDEX))?;
    }
    ensure!(
        same_index(&current, wanted),
        "the copy's Git index doesn't match the worktree's"
    );
    // Exits with 1 when files differ from the index, which is normal here.
    git::output(git::plain(root).args(["update-index", "-q", "--refresh"]))?;
    Ok(())
}

/// Compare all but the tags: they also say which files are missing.
fn same_index(a: &[u8], b: &[u8]) -> bool {
    let key = |e: IndexEntry<'_>| {
        (
            e.mode.to_vec(),
            e.object.to_vec(),
            e.stage.to_vec(),
            e.path.to_vec(),
            e.is_sparse(),
        )
    };
    IndexEntry::all(a).map(key).eq(IndexEntry::all(b).map(key))
}

fn set_index(root: &Path, current: &[u8], wanted: &[u8]) -> Result<()> {
    let old: HashSet<_> = git::split_nul(current).collect();
    let new: HashSet<_> = git::split_nul(wanted).collect();
    let mut input = Vec::new();
    for entry in git::split_nul(current)
        .filter(|line| !new.contains(line))
        .filter_map(|line| IndexEntry::all(line).next())
    {
        // Mode 0 removes the path; the object is not looked at.
        input.extend([b"0 ", entry.object, b" 0\t"].concat());
        input.extend(entry.path);
        input.push(0);
    }
    let mut sparse = Vec::new();
    for entry in git::split_nul(wanted)
        .filter(|line| !old.contains(line))
        .filter_map(|line| IndexEntry::all(line).next())
    {
        for part in [
            entry.mode,
            b" ",
            entry.object,
            b" ",
            entry.stage,
            b"\t",
            entry.path,
            b"\0",
        ] {
            input.extend(part);
        }
        if entry.is_sparse() {
            sparse.extend(entry.as_path().as_os_str().as_bytes());
            sparse.push(0);
        }
    }
    git::feed(
        git::plain(root).args(["update-index", "-z", "--index-info"]),
        &input,
    )?;
    if !sparse.is_empty() {
        git::feed(
            git::plain(root).args(["update-index", "-z", "--skip-worktree", "--stdin"]),
            &sparse,
        )?;
    }
    Ok(())
}
