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
use crate::tree::{self, Stat, lstat, remove_all, remove_unless_own};
use entrepot_core::protocol::GitState;
use entrepot_core::{Entry, Hash, Kind, Manifest, RelPath, write_atomic};
use jdx_err::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{
    DirBuilderExt as _, DirEntryExt as _, MetadataExt as _, OpenOptionsExt as _,
    PermissionsExt as _, symlink,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A copy of a worktree and what entrepot knows about it.
#[derive(Debug, Clone)]
pub struct CopyDir {
    pub dir: PathBuf,
    /// The name of the worktree's directory, which some tools print.
    pub name: String,
}

impl CopyDir {
    pub fn tree(&self) -> PathBuf {
        self.work().join(&self.name)
    }

    /// Holds the worktree and nothing else, because a project may be called
    /// `state` or like any other file in `dir`.
    pub fn work(&self) -> PathBuf {
        self.dir.join("work")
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

/// The worker's disk can't hold the snapshot as it is. Trying again is no help.
#[derive(Debug)]
pub struct BadName(String);

impl std::fmt::Display for BadName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for BadName {}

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
        recorded: false,
        latest: 0,
        behind: false,
    };
    prepare(copy)?;
    writer.make_root()?;
    let old = load_state(copy);
    writer.recorded = old.version == STATE_VERSION;
    writer.latest = old.latest;
    writer.behind = tree::now() <= old.latest;
    let known: HashMap<&RelPath, &(Entry, Stat)> =
        old.files.iter().map(|f| (&f.0.path, f)).collect();

    for (entry, _) in &old.files {
        if manifest.get(entry.path.as_bytes()).is_none() {
            writer.delete(&entry.path)?;
        }
    }
    note_new_files(copy, &old, &known, manifest)?;
    let names = Names::of(manifest);
    names.respell(&mut writer)?;
    // It may know a directory under a name that is about to become a link's.
    writer.real_dirs.clear();
    let mut files = Vec::with_capacity(manifest.entries().len());
    for entry in manifest.entries() {
        keep_going()?;
        let stat = match writer.place(entry, known.get(&entry.path).copied()) {
            Err(e) if is_bad_name(&e) => {
                let message = format!("the worker's disk can't store the name `{}`", entry.path);
                return Err(BadName(message).into());
            }
            stat => stat.wrap_err_with(|| format!("could not write `{}`", entry.path))?,
        };
        files.push((entry.clone(), stat));
    }
    prepare_scan(copy, &git.excludes)?;
    remove_extra(copy, manifest, &mut writer)?;
    // Such as that of a submodule without files, if a command's file was in it.
    writer.real_dirs.clear();
    for entry in manifest.entries() {
        if matches!(entry.kind, Kind::Dir) {
            writer.make_parents(&entry.path)?;
            writer.make_dir(entry.path.as_path())?;
        }
    }
    names.check(&root)?;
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

/// What macOS says about a name that isn't valid Unicode.
fn is_bad_name(error: &jdx_err::Report) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.raw_os_error() == Some(libc::EILSEQ))
}

/// The names that the snapshot has in each directory, starting at the root.
///
/// To some filesystems, such as that of macOS, `a` and `A` are the same name,
/// and so are two ways to write `é`. Such a file is found under each of them,
/// although a listing shows only one.
struct Names<'a>(BTreeMap<&'a Path, BTreeSet<&'a OsStr>>);

impl<'a> Names<'a> {
    fn of(manifest: &'a Manifest) -> Self {
        let mut names: BTreeMap<&Path, BTreeSet<&OsStr>> = BTreeMap::new();
        for entry in manifest.entries() {
            for path in entry.path.parents().chain([entry.path.as_path()]) {
                if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
                    names.entry(dir).or_default().insert(name);
                }
            }
        }
        Self(names)
    }

    /// The names that a listing of `dir` doesn't show, each with those that it
    /// shows for the same file. One of them is the same name in another spelling,
    /// and any others are hard links.
    fn wrong(dir: &Path, names: &BTreeSet<&'a OsStr>) -> Result<Vec<(&'a OsStr, Vec<OsString>)>> {
        let mut there = HashMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            there.insert(entry.file_name(), entry.ino());
        }
        let mut wrong = Vec::new();
        for name in names.iter().filter(|name| !there.contains_key(**name)) {
            let inode = lstat(&dir.join(name))?.map(|meta| meta.ino());
            let shown = there.iter().filter(|(_, other)| Some(**other) == inode);
            wrong.push((*name, shown.map(|(shown, _)| shown.clone()).collect()));
        }
        Ok(wrong)
    }

    /// Give what is there under another spelling the right one, so that build
    /// output in a renamed directory stays.
    fn respell(&self, writer: &mut Writer<'_>) -> Result<()> {
        for (dir, names) in &self.0 {
            let full = writer.root.join(dir);
            // Not below links. Those above it have their right names by now.
            let real = dir.as_os_str().is_empty()
                || writer.reachable(&RelPath::new(dir.as_os_str().as_bytes())?)?
                    && usable_dir(&full)?;
            if !real {
                continue;
            }
            for (name, shown) in Self::wrong(&full, names)? {
                match &shown[..] {
                    [] => {}
                    // If both are in the snapshot, `check` reports it.
                    [shown] if names.contains(&**shown) => {}
                    [shown] => fs::rename(full.join(shown), full.join(name))?,
                    // Nothing tells which one it is, and renaming a file to
                    // another of its names does nothing. It is written again.
                    _ => match fs::remove_file(full.join(name)) {
                        // It was also the other spelling of the name before.
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        result => result?,
                    },
                }
            }
        }
        Ok(())
    }

    /// Fail unless every name is there exactly as in the snapshot.
    fn check(&self, root: &Path) -> Result<()> {
        for (dir, names) in &self.0 {
            let Some((name, shown)) = Self::wrong(&root.join(dir), names)?.into_iter().next()
            else {
                continue;
            };
            let name = dir.join(name);
            // Everything in the snapshot was just written under its own name, so
            // only another one from there can be in the way.
            let in_snapshot = shown.iter().find(|shown| names.contains(&***shown));
            let Some(shown) = in_snapshot.or(shown.first()) else {
                bail!("`{}` is missing in the copy", name.display());
            };
            let message = format!(
                "`{}` and `{}` are the same file on the worker's disk, so it can't hold this worktree",
                dir.join(shown).display(),
                name.display()
            );
            return Err(BadName(message).into());
        }
        Ok(())
    }
}

/// Record the files that are about to be made. If this update is interrupted,
/// the next one may have to delete them, and it finds ignored files only here.
fn note_new_files(
    copy: &CopyDir,
    old: &State,
    known: &HashMap<&RelPath, &(Entry, Stat)>,
    manifest: &Manifest,
) -> Result<()> {
    let mut new = manifest
        .entries()
        .iter()
        .filter(|entry| !known.contains_key(&entry.path))
        // No file is like this, so none counts as unchanged because of it.
        .map(|entry| (entry.clone(), Stat::default()))
        .peekable();
    if new.peek().is_none() {
        return Ok(());
    }
    let state = State {
        version: STATE_VERSION,
        files: old.files.iter().cloned().chain(new).collect(),
        latest: old.latest,
    };
    write_atomic(&copy.state(), &postcard::to_stdvec(&state)?)?;
    Ok(())
}

/// Note that a command just finished in the copy, so that files written later
/// get later times even when the clock is set back.
pub fn finished(copy: &CopyDir) -> Result<()> {
    if !usable_dir(&copy.dir)? {
        // The command has replaced it, so this is no longer the copy.
        return Ok(());
    }
    let mut state = load_state(copy);
    if state.version == STATE_VERSION {
        state.latest = state.latest.max(tree::now());
        write_atomic(&copy.state(), &postcard::to_stdvec(&state)?)?;
    }
    Ok(())
}

fn load_state(copy: &CopyDir) -> State {
    remove_unless_own(&copy.state())
        .and_then(|()| fs::read(copy.state()))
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
    /// Whether it is known what the last update wrote.
    recorded: bool,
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
            .wrap_err("could not create the copy")?;
        usable_dir(self.root)?;
        Ok(())
    }

    /// Whether all directories above `path` are real, so that using the path
    /// can't reach outside the copy.
    fn reachable(&mut self, path: &RelPath) -> Result<bool> {
        for parent in path.parents() {
            if self.real_dirs.contains(parent) {
                continue;
            }
            if !usable_dir(&self.root.join(parent))? {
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
        if !usable_dir(&full)? {
            remove_all(&full)?;
            fs::create_dir(&full)?;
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
            if self.may_stay(entry, &stat, known) && self.already_right(entry, &full, &meta)? {
                return Ok(Stat::of(&fs::symlink_metadata(&full)?));
            }
            remove_unless_file(&full, &meta)?;
            if meta.is_dir() {
                // All below it are gone, also under other spellings.
                self.real_dirs.clear();
            }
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

    /// Whether the modification time of a file that has the right content is one
    /// that builds in the copy know. A command can put the content of the next
    /// snapshot there itself, with an old time as `cp -p` does. What was built
    /// from the file before would then seem to be up to date.
    fn may_stay(&self, entry: &Entry, stat: &Stat, known: Option<&(Entry, Stat)>) -> bool {
        let Kind::File { hash, .. } = &entry.kind else {
            return true;
        };
        // Without a record, all is as new or as old as it seems.
        !self.recorded
            || known.is_some_and(|(old, old_stat)| {
                matches!(&old.kind, Kind::File { hash: before, .. } if before == hash)
                    && old_stat.mtime == stat.mtime
                    // Only noted by an update that was interrupted.
                    && *old_stat != Stat::default()
            })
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
                // One with another name may also be a file outside the copy.
                if !meta.is_file() || meta.len() != *size || meta.nlink() != 1 {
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

/// Whether this is a real directory. If so, files in it can be changed
/// afterwards, also when a command made it read-only.
pub fn usable_dir(dir: &Path) -> Result<bool> {
    let Some(meta) = lstat(dir)?.filter(fs::Metadata::is_dir) else {
        return Ok(false);
    };
    let mode = Stat::of(&meta).permissions();
    if mode & 0o700 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700))?;
    }
    Ok(true)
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
    // A command can have put links in it.
    remove_all(&scan)?;
    for dir in ["objects", "refs", "info"] {
        fs::create_dir_all(scan.join(dir))?;
    }
    fs::write(scan.join("HEAD"), "ref: refs/heads/none\n")?;
    fs::write(
        scan.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\texcludesFile = /dev/null\n\
         \tprecomposeunicode = false\n",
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
            if remove_like_git(copy, path)? {
                writer.applied.deleted += 1;
                continue;
            }
            if let Some(dir) = path.strip_suffix(b"/") {
                let rel = RelPath::new(dir)?;
                writer.reachable(&rel)?;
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

/// Delete what a command left under a name such as `.GIT`, if `path` is below
/// that. No snapshot has such a path, because on some filesystems it is `.git`.
fn remove_like_git(copy: &CopyDir, path: &[u8]) -> Result<bool> {
    let first = path.split(|b| *b == b'/').next().unwrap_or_default();
    let like_git = first != b".git" && first.eq_ignore_ascii_case(b".git");
    if like_git {
        remove_all(&copy.tree().join(OsStr::from_bytes(first)))?;
    }
    Ok(like_git)
}

/// Whether the repository of [`prepare_scan`] is there, without links.
fn has_scan(copy: &CopyDir) -> Result<bool> {
    let scan = copy.scan();
    if !usable_dir(&scan)? {
        return Ok(false);
    }
    for dir in ["objects", "refs", "info"] {
        if !usable_dir(&scan.join(dir))? {
            return Ok(false);
        }
    }
    for file in ["HEAD", "config", "info/exclude"] {
        if !lstat(&scan.join(file))?.is_some_and(|meta| meta.is_file()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Undo what a command did to the directories above the worktree, before
/// anything else is done to the copy. Through a link there, everything would
/// happen outside the copy.
pub fn prepare(copy: &CopyDir) -> Result<()> {
    ensure!(
        lstat(&copy.dir)?.is_none() || usable_dir(&copy.dir)?,
        "{} is not a directory",
        copy.dir.display()
    );
    let work = copy.work();
    if !usable_dir(&work)? {
        remove_all(&work).wrap_err("could not clear the copy")?;
    }
    Ok(())
}

/// Prepare a copy for another worktree of the same project: delete ignored
/// files, except directories marked as caches, such as Cargo's `target`.
///
/// Those keep the build fast and are checked by the tool that made them. Other
/// ignored files belong to the worktree that made them.
pub fn hand_over(copy: &CopyDir) -> Result<()> {
    prepare(copy)?;
    if !has_scan(copy)? || !usable_dir(&copy.tree())? {
        return remove_all(&copy.tree()).wrap_err("could not clear the copy");
    }
    let ignored = list(copy, &["--ignored", "--directory"])?;
    for path in git::split_nul(&ignored) {
        if remove_like_git(copy, path)? {
            continue;
        }
        let path = path.strip_suffix(b"/").unwrap_or(path);
        let rel = RelPath::new(path)?;
        let full = copy.tree().join(rel.as_path());
        if !is_cache(&full) {
            for parent in rel.parents() {
                usable_dir(&copy.tree().join(parent))?;
            }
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
    usable_dir(&dir)?;
    // Only the index stays, because it saves Git from reading every file. It
    // can refer to objects that a command made, and those go, since Git would
    // prefer them to the real ones even when they are damaged.
    let keep_index = !has_objects(&dir.join("objects"))?;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        // Git would write through a link.
        let is_index = entry.file_name() == "index" && entry.file_type()?.is_file();
        if !(is_index && keep_index) {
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
    // All that the account's own settings could change is set here.
    let mut config = String::from(
        "[core]\n\tbare = false\n\tlogallrefupdates = true\n\
         \texcludesFile = /dev/null\n\tattributesFile = /dev/null\n\
         \tautocrlf = false\n\teol = native\n\tfilemode = true\n\
         \tignorecase = false\n\tprecomposeunicode = false\n\tsymlinks = true\n",
    );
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

/// Whether there is anything but what [`reset_git`] itself puts there.
fn has_objects(dir: &Path) -> Result<bool> {
    if !usable_dir(dir)? {
        return Ok(true);
    }
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let empty = name == "info"
            || (name == "pack"
                && usable_dir(&dir.join("pack"))?
                && fs::read_dir(dir.join("pack"))?.next().is_none());
        if !empty {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reset_index(root: &Path, dir: &Path, wanted: &[u8]) -> Result<()> {
    let mut current = git::index(|| git::plain(root)).unwrap_or_else(|_| {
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
        set_index(root, dir, &current, wanted)?;
        current = git::index(|| git::plain(root))?;
    }
    ensure!(
        same_index(&current, wanted),
        "the copy's Git index doesn't match the worktree's"
    );
    // Exits with 1 when files differ from the index, which is normal here.
    git::output(git::plain(root).args(["update-index", "-q", "--refresh"]))?;
    Ok(())
}

/// Compare all that matters. The tags can also say other things.
fn same_index(a: &[u8], b: &[u8]) -> bool {
    let key = |e: IndexEntry<'_>| {
        (
            e.mode.to_vec(),
            e.object.to_vec(),
            e.stage.to_vec(),
            e.path.to_vec(),
            (
                e.is_sparse(),
                e.is_intent_to_add(),
                e.is_assumed_unchanged(),
            ),
        )
    };
    IndexEntry::all(a).map(key).eq(IndexEntry::all(b).map(key))
}

fn set_index(root: &Path, dir: &Path, current: &[u8], wanted: &[u8]) -> Result<()> {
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
    let (mut sparse, mut assumed, mut intents) = (Vec::new(), Vec::new(), Vec::new());
    for entry in git::split_nul(wanted)
        .filter(|line| !old.contains(line))
        .filter_map(|line| IndexEntry::all(line).next())
    {
        if entry.is_assumed_unchanged() {
            assumed.extend([entry.path, b"\0"].concat());
        }
        if entry.is_intent_to_add() {
            intents.push(entry);
            continue;
        }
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
            sparse.extend([entry.path, b"\0"].concat());
        }
    }
    git::feed(
        git::plain(root).args(["update-index", "-z", "--index-info"]),
        &input,
    )?;
    add_intents(root, dir, &intents)?;
    for (flag, paths) in [("--skip-worktree", sparse), ("--assume-unchanged", assumed)] {
        if !paths.is_empty() {
            git::feed(
                git::plain(root).args(["update-index", "-z", flag, "--stdin"]),
                &paths,
            )?;
        }
    }
    Ok(())
}

/// Do what `git add -N` did in the worktree. Git takes the mode from a file,
/// but the real one may be gone or changed, so this shows it stand-ins.
fn add_intents(root: &Path, dir: &Path, entries: &[IndexEntry<'_>]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    // In `.git`, where the next update removes it if this one is interrupted.
    let stand_ins = dir.join("entrepot-stand-ins");
    fs::create_dir(&stand_ins)?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = stand_ins.join(RelPath::new(entry.path)?.as_path());
        fs::create_dir_all(path.parent().expect("it is below the directory"))?;
        if entry.mode == b"120000" {
            symlink("x", &path)?;
        } else {
            fs::write(&path, "")?;
            let mode = if entry.mode == b"100755" {
                0o755
            } else {
                0o644
            };
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
        paths.extend([entry.path, b"\0"].concat());
    }
    git::feed(
        git::plain(root)
            .env("GIT_DIR", dir)
            .env("GIT_WORK_TREE", &stand_ins)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args([
                "-c",
                "core.filemode=true",
                "-c",
                "core.symlinks=true",
                "-c",
                "core.ignorecase=false",
                "add",
                "-N",
                "-f",
            ])
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"]),
        &paths,
    )?;
    Ok(remove_all(&stand_ins)?)
}
