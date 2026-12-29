//! What entrepot keeps on the worker, and who may use it when.
//!
//! ```text
//! bin/                  entrepot itself, one file for each build of it
//! locks/                never deleted, so that a lock always means the same thing
//! queue/                one ticket for each run that waits or runs
//! trash/                what is being deleted
//! notes/  told          what to tell whoever runs a command next, and when it was
//! disk                  how full the disk was lately
//! deleted*              there are deleted copies that other tools don't know of
//! shared-<name>         the size of a directory that belongs to another tool, and
//!                       its settings then
//! projects/<project>/
//!     git/              Git objects, shared by the project's copies
//!     blobs/            file contents that were sent
//!     growth            how much disk space its runs add
//!     <n>/              a copy: its worktree and what is known about it
//! ```
//!
//! This layout is also the record of what there is: everything is made at a
//! place that says what it is and which run or worktree it is for. The only
//! thing outside is a run's temporary directory, whose name follows from the
//! run's ticket, and the ticket is there first.
//!
//! A run holds a shared lock on its project and an exclusive one on its copy.
//! Deleting takes an exclusive lock, and skips what is in use.

use crate::disk;
use entrepot_core::protocol::Project;
use entrepot_core::write_atomic;
use entrepot_snapshot::{CopyDir, remove_all, remove_unless_own, usable_dir};
use eyre::{Context as _, Result, ensure};
use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

/// Released when dropped, or when the process ends in any way.
#[derive(Debug)]
pub struct Lock(File);

fn open_lock(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

impl Lock {
    pub fn exclusive(path: &Path) -> io::Result<Self> {
        let file = open_lock(path)?;
        file.lock()?;
        Ok(Self(file))
    }

    /// None while someone has it exclusively.
    pub fn try_shared(path: &Path) -> io::Result<Option<Self>> {
        let file = open_lock(path)?;
        match file.try_lock_shared() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// None when someone else has it.
    pub fn try_exclusive(path: &Path) -> io::Result<Option<Self>> {
        let file = open_lock(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        for dir in ["bin", "locks", "notes", "queue", "trash", "projects"] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(root.join(dir))
                .wrap_err_with(|| format!("could not create {}", root.join(dir).display()))?;
        }
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.root.join("locks").join(name)
    }

    /// Hold this for as long as a run may write anything.
    pub fn mark_run(&self) -> io::Result<Lock> {
        let file = open_lock(&self.lock_path("runs"))?;
        file.lock_shared()?;
        // Setting a time needs no space on a full disk.
        file.set_modified(SystemTime::now())?;
        Ok(Lock(file))
    }

    /// None while there is a run, else when the last one started. If that is the
    /// same later on, there was none in between.
    pub fn last_run(&self) -> io::Result<Option<SystemTime>> {
        match Lock::try_exclusive(&self.lock_path("runs"))? {
            Some(Lock(file)) => Ok(Some(file.metadata()?.modified()?)),
            None => Ok(None),
        }
    }

    /// Something to tell whoever runs a command next, or none any more.
    pub fn set_note(&self, name: &str, text: Option<&str>) -> Result<()> {
        let file = self.root.join("notes").join(name);
        match text {
            Some(text) => write_atomic(&file, text.as_bytes())?,
            None if file.exists() => fs::remove_file(file)?,
            None => {}
        }
        Ok(())
    }

    /// What there is to tell, at most once an hour.
    pub fn notes(&self) -> Vec<String> {
        // Runs that start together must not all find that nobody was told.
        let Ok(_lock) = Lock::exclusive(&self.lock_path("notes")) else {
            return vec![];
        };
        let told = self.root.join("told");
        let notes: Vec<_> = names(&self.root.join("notes"))
            .iter()
            // One that is still being written, or never was finished.
            .filter(|name| !name.ends_with(".tmp"))
            .filter_map(|name| fs::read_to_string(self.root.join("notes").join(name)).ok())
            .collect();
        let recently = modified(&told)
            .is_some_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(3600));
        if notes.is_empty() || recently {
            return vec![];
        }
        let _ = fs::write(told, "");
        notes
    }

    /// Exists when copies were deleted and other tools haven't been told yet.
    pub fn deleted_marker(&self) -> PathBuf {
        self.root.join("deleted")
    }

    /// The same, while they are being told. Copies deleted meanwhile make a new
    /// marker, and this one stays if telling them fails.
    pub fn telling_marker(&self) -> PathBuf {
        self.root.join("deleted.telling")
    }

    pub fn projects(&self) -> Vec<ProjectDir> {
        names(&self.root.join("projects"))
            .into_iter()
            .map(|id| self.project_dir(id))
            .collect()
    }

    pub fn project(&self, project: &Project) -> Result<ProjectDir> {
        let plain = |s: &str| {
            !s.is_empty()
                && !s.starts_with('.')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        ensure!(
            plain(&project.id) && plain(&project.name),
            "`{}` can't be used as a project's name",
            project.id
        );
        Ok(self.project_dir(project.id.clone()))
    }

    fn project_dir(&self, id: String) -> ProjectDir {
        ProjectDir {
            store: self.clone(),
            dir: self.root.join("projects").join(&id),
            id,
        }
    }

    pub fn copies(&self) -> Vec<Copy> {
        self.projects()
            .iter()
            .flat_map(ProjectDir::copies)
            .collect()
    }

    /// Move something out of the way at once. The caller deletes the trash when
    /// there is time.
    pub fn discard(&self, path: &Path) -> io::Result<()> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let to = self
            .root
            .join("trash")
            .join(format!("{}-{n}", std::process::id()));
        remove_all(&to)?;
        let moved = fs::rename(path, &to).or_else(|e| {
            // For a link, it would change what the link points to.
            let real = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
            if e.kind() != io::ErrorKind::PermissionDenied || !real {
                return Err(e);
            }
            // A directory that a command made read-only can't be moved.
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            fs::rename(path, &to)
        });
        match moved {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Several processes may do this at once; each deletes what is still there.
    pub fn empty_trash(&self) {
        for name in names(&self.root.join("trash")) {
            let _ = remove_all(&self.root.join("trash").join(name));
        }
    }

    /// Delete what is cheapest to replace until enough space is free: files that
    /// were sent, then idle copies, the least useful first.
    /// Returns whether it is.
    pub fn make_room(&self, wanted: u64) -> Result<bool> {
        if !disk::Space::of(&self.root)?.below(wanted) {
            return Ok(true);
        }
        self.empty_trash();
        for project in self.projects() {
            let _ = project.delete_sent(Duration::ZERO);
        }
        for copy in by_usefulness(self.copies()) {
            if !disk::Space::of(&self.root)?.below(wanted) {
                return Ok(true);
            }
            // One that can't be deleted must not keep the others.
            let _ = copy.delete_if_idle();
            self.empty_trash();
        }
        for project in self.projects() {
            if !disk::Space::of(&self.root)?.below(wanted) {
                return Ok(true);
            }
            let _ = project.delete_if_unused();
            self.empty_trash();
        }
        Ok(!disk::Space::of(&self.root)?.below(wanted))
    }
}

/// Ends a recorded size if something in the copy is closed.
const CLOSED: &str = " closed";

/// Copies whose worktree is gone, then the longest unused.
pub fn by_usefulness(mut copies: Vec<Copy>) -> Vec<Copy> {
    copies.sort_by_key(|copy| (copy.owner().is_some(), copy.last_used()));
    copies
}

fn names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

#[derive(Debug, Clone)]
pub struct ProjectDir {
    store: Store,
    pub dir: PathBuf,
    pub id: String,
}

impl ProjectDir {
    pub fn lock_path(&self) -> PathBuf {
        self.store.lock_path(&self.id)
    }

    pub fn git(&self) -> PathBuf {
        self.dir.join("git")
    }

    pub fn blobs(&self) -> PathBuf {
        self.dir.join("blobs")
    }

    /// Delete what the copies shared, once there are none and no run needs it.
    pub fn delete_if_unused(&self) -> Result<bool> {
        let Some(_unused) = Lock::try_exclusive(&self.lock_path())? else {
            return Ok(false);
        };
        if !self.copies().is_empty() {
            return Ok(false);
        }
        self.store.discard(&self.dir)?;
        Ok(true)
    }

    /// Held by a run from when it says which files it lacks until its copy has
    /// them, which is much shorter than the run.
    pub fn sent_lock_path(&self) -> PathBuf {
        self.store.lock_path(&format!("{}.sent", self.id))
    }

    /// Delete files that were sent longer ago than this, unless a run is about to
    /// use them. The copies have what they need, and what another one lacks is
    /// sent again.
    pub fn delete_sent(&self, age: Duration) -> Result<bool> {
        let Some(_unused) = Lock::try_exclusive(&self.sent_lock_path())? else {
            return Ok(false);
        };
        for name in names(&self.blobs()) {
            let file = self.blobs().join(&name);
            let sent = modified(&file).and_then(|t| t.elapsed().ok());
            // One that isn't complete belongs to a process that was killed.
            if name.ends_with(".tmp") || sent.unwrap_or_default() >= age {
                // One that can't be deleted must not keep the others.
                let _ = fs::remove_file(file);
            }
        }
        Ok(true)
    }

    fn copy(&self, n: u32) -> Copy {
        Copy {
            store: self.store.clone(),
            dir: self.dir.join(n.to_string()),
            lock: self.store.lock_path(&format!("{}.{n}", self.id)),
        }
    }

    pub fn copies(&self) -> Vec<Copy> {
        names(&self.dir)
            .iter()
            .filter_map(|name| name.parse().ok())
            .map(|n| self.copy(n))
            .collect()
    }

    /// Choose the copy for a worktree and lock it. Calls `wait` while another
    /// run has it.
    ///
    /// `live` are the worktrees that existed at some time after `listed`. One
    /// that isn't among them may be newer.
    pub fn choose(
        &self,
        worktree: &str,
        live: &[String],
        listed: SystemTime,
        wait: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Chosen> {
        loop {
            // Held only while looking, so that two runs don't take the same one.
            let choosing = Lock::exclusive(&self.store.lock_path(&format!("{}.choose", self.id)))?;
            let mut copies = Vec::new();
            for copy in self.copies() {
                if copy.usable() {
                    copies.push(copy);
                } else if let Some(_lock) = copy.try_lock()? {
                    // If this fails, it stays unused.
                    let _ = self.store.discard(&copy.dir);
                }
            }
            for copy in &copies {
                let gone = |owner: String| owner != worktree && !live.contains(&owner);
                if copy.owner().is_some_and(gone) && copy.last_used() < listed {
                    let _ = copy.remove("owner");
                }
            }
            if let Some(copy) = copies
                .iter()
                .find(|copy| copy.owner().as_deref() == Some(worktree))
            {
                if let Some(lock) = copy.try_lock()? {
                    if !copy.usable() {
                        // Deleted since it was listed.
                        continue;
                    }
                    let _ = copy.remove("wanted");
                    let origin = if copy.is_inherited() {
                        Origin::Inherited
                    } else {
                        Origin::Own
                    };
                    return Ok(Chosen {
                        copy: copy.clone(),
                        lock,
                        origin,
                    });
                }
                // Background processes of the last run may go on until someone
                // needs the copy.
                let _ = copy.write("wanted", "");
                drop(choosing);
                wait()?;
                continue;
            }

            // Build output from another worktree beats none at all.
            for copy in by_usefulness(copies.clone()) {
                if (copy.owner().is_none() || copy.idle() > BORROW_AFTER)
                    && let Some(lock) = copy.try_lock()?
                    && copy.usable()
                {
                    // Until the run gets to it, which it may never do.
                    copy.write("inherited", "")?;
                    let _ = copy.remove("wanted");
                    copy.set_owner(worktree)?;
                    return Ok(Chosen {
                        copy,
                        lock,
                        origin: Origin::Inherited,
                    });
                }
            }
            for n in 1.. {
                let copy = self.copy(n);
                if !copy.dir.exists()
                    && let Some(lock) = copy.try_lock()?
                    && !copy.dir.exists()
                {
                    fs::create_dir_all(&copy.dir)?;
                    copy.set_owner(worktree)?;
                    return Ok(Chosen {
                        copy,
                        lock,
                        origin: Origin::New,
                    });
                }
            }
        }
    }
}

/// After this long without use, another worktree may take a copy over.
const BORROW_AFTER: Duration = Duration::from_secs(3600);

#[derive(Debug)]
pub struct Chosen {
    pub copy: Copy,
    pub lock: Lock,
    pub origin: Origin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Own,
    /// It was another worktree's.
    Inherited,
    New,
}

#[derive(Debug, Clone)]
pub struct Copy {
    store: Store,
    pub dir: PathBuf,
    lock: PathBuf,
}

impl Copy {
    pub fn worktree(&self, name: &str) -> CopyDir {
        CopyDir {
            dir: self.dir.clone(),
            name: name.to_owned(),
        }
    }

    pub fn try_lock(&self) -> io::Result<Option<Lock>> {
        Lock::try_exclusive(&self.lock)
    }

    /// Whether it is there and really a directory. Makes it accessible again if
    /// a command changed that.
    fn usable(&self) -> bool {
        usable_dir(&self.dir).unwrap_or(false)
    }

    /// Where something is noted about the copy. All use of the notes goes
    /// through here: a command can put a link in place of the copy or of a
    /// note, and what that points to isn't entrepot's.
    fn note(&self, name: &str) -> io::Result<PathBuf> {
        if !self.usable() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let file = self.dir.join(name);
        remove_unless_own(&file)?;
        Ok(file)
    }

    fn has(&self, name: &str) -> bool {
        self.note(name).is_ok_and(|file| file.exists())
    }

    pub fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.note(name).ok()?).ok()
    }

    pub fn write(&self, name: &str, text: &str) -> io::Result<()> {
        write_atomic(&self.note(name)?, text.as_bytes())
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.note(name)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    pub fn owner(&self) -> Option<String> {
        self.read("owner")
    }

    fn set_owner(&self, worktree: &str) -> io::Result<()> {
        self.write("owner", worktree)?;
        self.touch()
    }

    /// Whether it still has everything of the worktree that had it before.
    fn is_inherited(&self) -> bool {
        self.has("inherited")
    }

    /// Whether another run waits for it.
    pub fn is_wanted(&self) -> bool {
        self.has("wanted")
    }

    /// Only what the new worktree may have is left.
    pub fn handed_over(&self) -> io::Result<()> {
        self.remove("inherited")
    }

    pub fn touch(&self) -> io::Result<()> {
        let before = self.last_used();
        let file = File::create(self.note("used")?)?;
        file.set_modified(SystemTime::now())?;
        // Every use has a time of its own, however slowly the clock ticks.
        if self.last_used() == before {
            file.set_modified(before + Duration::from_millis(1))?;
        }
        Ok(())
    }

    pub fn last_used(&self) -> SystemTime {
        let used = self.note("used").ok().and_then(|file| modified(&file));
        used.unwrap_or(SystemTime::UNIX_EPOCH)
    }

    pub fn idle(&self) -> Duration {
        self.last_used().elapsed().unwrap_or_default()
    }

    /// Its size when it was last measured, unless it was used since. Not if
    /// something in it is closed, since the size doesn't tell how much that is.
    pub fn known_size(&self) -> Option<u64> {
        let (bytes, closed) = self.recorded_size(self.last_used())?;
        (!closed).then_some(bytes)
    }

    /// Its size when it was last measured, measuring it if it was used since.
    pub fn size(&self) -> u64 {
        // Before measuring: what a run changes meanwhile isn't in the result,
        // and the run marks the copy as used when it ends.
        let used = self.last_used();
        if let Some((bytes, _)) = self.recorded_size(used) {
            return bytes;
        }
        let mut measured = disk::measure(&self.dir, false);
        if measured.partial {
            let Ok(Some(_lock)) = self.try_lock() else {
                return measured.bytes;
            };
            measured = disk::measure(&self.dir, true);
        }
        // Too small a size would hide the copy from the limits until it is used
        // again.
        if !measured.partial {
            self.record_size(used, measured.bytes, !measured.closed.is_empty());
        }
        measured.bytes
    }

    /// The size, and whether something in it is closed.
    fn recorded_size(&self, used: SystemTime) -> Option<(u64, bool)> {
        let text = self.read("size")?;
        let (bytes, of) = text.split_once(' ')?;
        let closed = of.strip_suffix(CLOSED);
        (closed.unwrap_or(of) == stamp(used)).then_some((bytes.parse().ok()?, closed.is_some()))
    }

    /// `used` tells which use of the copy the size belongs to.
    fn record_size(&self, used: SystemTime, bytes: u64, closed: bool) {
        let closed = if closed { CLOSED } else { "" };
        let _ = self.write("size", &format!("{bytes} {}{closed}", stamp(used)));
    }

    pub fn delete_if_idle(&self) -> Result<bool> {
        let Some(_lock) = self.try_lock()? else {
            return Ok(false);
        };
        // Other tools may have made a note of it.
        let _ = fs::write(self.store.deleted_marker(), "");
        self.store
            .discard(&self.dir)
            .wrap_err_with(|| format!("could not delete {}", self.dir.display()))?;
        Ok(true)
    }
}

fn stamp(time: SystemTime) -> String {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    since.unwrap_or_default().as_nanos().to_string()
}

pub fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ProjectDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let project = store
            .project(&Project {
                id: "demo-1".into(),
                name: "demo".into(),
            })
            .unwrap();
        (dir, project)
    }

    fn choose(project: &ProjectDir, worktree: &str, live: &[&str]) -> Chosen {
        let live: Vec<_> = live.iter().map(|s| (*s).to_owned()).collect();
        project
            .choose(worktree, &live, SystemTime::now(), &mut || {
                eyre::bail!("busy")
            })
            .unwrap()
    }

    #[test]
    fn a_worktree_gets_its_copy_back() {
        let (_dir, project) = project();
        let live = ["a", "b"];
        let a = choose(&project, "a", &live);
        let b = choose(&project, "b", &live);
        assert_eq!((a.origin, b.origin), (Origin::New, Origin::New));
        assert_ne!(a.copy.dir, b.copy.dir);
        let dir = a.copy.dir.clone();
        drop(a);
        let again = choose(&project, "a", &live);
        assert_eq!((again.origin, again.copy.dir), (Origin::Own, dir));
    }

    #[test]
    fn a_busy_copy_is_waited_for() {
        let (_dir, project) = project();
        let held = choose(&project, "a", &["a"]);
        let live = ["a".to_owned()];
        let result = project.choose("a", &live, SystemTime::now(), &mut || eyre::bail!("busy"));
        assert_eq!(result.unwrap_err().to_string(), "busy");
        assert!(held.copy.dir.join("wanted").exists());
        let mut held = Some(held);
        let chosen = project.choose("a", &live, SystemTime::now(), &mut || {
            held.take();
            Ok(())
        });
        assert_eq!(chosen.unwrap().origin, Origin::Own);
    }

    #[test]
    fn the_copy_of_a_deleted_worktree_is_inherited() {
        let (_dir, project) = project();
        let a = choose(&project, "a", &["a", "b"]);
        let dir = a.copy.dir.clone();
        // Not while it is in use.
        assert_eq!(choose(&project, "b", &["b"]).origin, Origin::New);
        drop(a);
        let c = choose(&project, "c", &["b", "c"]);
        assert_eq!((c.origin, c.copy.dir), (Origin::Inherited, dir));
    }

    #[test]
    fn a_worktree_that_is_newer_than_the_list_keeps_its_copy() {
        let (_dir, project) = project();
        let listed = SystemTime::now() - Duration::from_secs(1);
        let new = choose(&project, "new", &["a", "new"]);
        let choose_a = |listed| {
            let live = ["a".to_owned()];
            let mut wait = || eyre::bail!("busy");
            project.choose("a", &live, listed, &mut wait).unwrap()
        };
        drop(choose_a(listed));
        assert_eq!(new.copy.owner().as_deref(), Some("new"));
        // A later list without it means that it is gone.
        drop(choose_a(SystemTime::now() + Duration::from_secs(1)));
        assert_eq!(new.copy.owner(), None);
    }

    #[test]
    fn a_size_that_was_measured_during_a_run_is_not_kept() {
        let (_dir, project) = project();
        let copy = choose(&project, "a", &["a"]).copy;
        let used = copy.last_used();
        let early = copy.size();
        assert_eq!(copy.recorded_size(used), Some((early, false)));
        fs::write(copy.dir.join("output"), vec![1; 100_000]).unwrap();
        // At once, though the clock of a filesystem ticks slowly.
        for _ in 0..20 {
            let before = copy.last_used();
            copy.touch().unwrap();
            assert_ne!(copy.last_used(), before);
        }
        // Whoever measured during the run may only get to this now.
        copy.record_size(used, early, false);
        assert!(copy.size() >= early + 100_000);
    }

    #[test]
    fn a_size_that_is_too_small_is_not_kept() {
        let (_dir, project) = project();
        let copy = choose(&project, "a", &["a"]).copy;
        // Together they are longer than any path that can be looked at.
        let deep: PathBuf = std::iter::repeat_n("d".repeat(200), 15).collect();
        for name in ["a", "b"] {
            fs::create_dir_all(copy.dir.join(name).join(&deep)).unwrap();
        }
        fs::rename(copy.dir.join("b"), copy.dir.join("a").join(&deep).join("b")).unwrap();
        assert!(disk::measure(&copy.dir, true).partial);
        assert!(copy.size() > 0);
        assert_eq!(copy.recorded_size(copy.last_used()), None);
        // It can be deleted all the same.
        assert!(copy.delete_if_idle().unwrap());
        copy.store.empty_trash();
        assert!(names(&copy.store.root.join("trash")).is_empty());
    }

    #[test]
    fn a_link_in_place_of_a_copy_in_use_is_left_alone() {
        let (dir, project) = project();
        let held = choose(&project, "a", &["a"]);
        let outside = dir.path().join("outside");
        fs::rename(&held.copy.dir, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &held.copy.dir).unwrap();
        let count = || fs::read_dir(&outside).unwrap().count();
        let before = count();
        let other = choose(&project, "a", &["a"]);
        assert_ne!(other.copy.dir, held.copy.dir);
        assert_eq!(count(), before);
        // Once nobody uses it, it goes.
        let link = held.copy.dir.clone();
        drop(held);
        choose(&project, "b", &["a", "b"]);
        assert!(!fs::symlink_metadata(&link).is_ok_and(|meta| meta.is_symlink()));
        assert_eq!(count(), before);
    }

    #[test]
    fn notes_that_a_command_replaced_are_not_used() {
        use std::os::unix::ffi::OsStrExt as _;
        let (dir, project) = project();
        let theirs = dir.path().join("theirs");
        fs::write(&theirs, "theirs").unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(1000);
        let file = File::options().write(true).open(&theirs).unwrap();
        file.set_modified(long_ago).unwrap();
        let replace: [&dyn Fn(&Path); 4] = [
            &|at| std::os::unix::fs::symlink(&theirs, at).unwrap(),
            &|at| fs::hard_link(&theirs, at).unwrap(),
            &|at| fs::create_dir_all(at.join("in")).unwrap(),
            // Reading it would wait forever.
            &|at| {
                let name = std::ffi::CString::new(at.as_os_str().as_bytes()).unwrap();
                // SAFETY: it is a string that ends with a zero byte.
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            },
        ];
        for replace in replace {
            let copy = choose(&project, "a", &["a"]).copy;
            for name in ["owner", "used", "wanted", "inherited", "size", "tools"] {
                let at = copy.dir.join(name);
                let _ = fs::remove_file(&at);
                replace(&at);
            }
            // What the end of a run does, and then the next one.
            assert!(!copy.is_wanted());
            copy.touch().unwrap();
            copy.size();
            assert_eq!(copy.read("tools"), None);
            copy.write("tools", "x").unwrap();
            let again = choose(&project, "a", &["a"]);
            assert_eq!(again.copy.owner().as_deref(), Some("a"));
            again.copy.handed_over().unwrap();
            assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
            assert_eq!(modified(&theirs), Some(long_ago));
        }
    }

    #[test]
    fn discarding_a_link_leaves_its_target_alone() {
        let (dir, project) = project();
        let target = dir.path().join("target");
        let closed = dir.path().join("closed");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&closed).unwrap();
        std::os::unix::fs::symlink(&target, closed.join("link")).unwrap();
        let set = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        set(&target, 0o755);
        set(&closed, 0o555);
        let _ = project.store.discard(&closed.join("link"));
        set(&closed, 0o755);
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn names_that_are_paths_are_refused() {
        let (_dir, project) = project();
        for bad in ["..", ".", "", "a/b", "../x"] {
            let id = bad.to_owned();
            let name = "x".to_owned();
            assert!(project.store.project(&Project { id, name }).is_err());
        }
    }

    #[test]
    fn copies_in_use_are_not_deleted() {
        let (_dir, project) = project();
        let a = choose(&project, "a", &["a", "b"]);
        drop(choose(&project, "b", &["a", "b"]));
        // More than any disk has.
        assert!(!project.store.make_room(u64::MAX).unwrap());
        assert!(a.copy.dir.exists());
        assert_eq!(project.copies().len(), 1);
    }

    #[test]
    fn a_note_that_is_being_written_is_not_told() {
        let (_dir, project) = project();
        let store = &project.store;
        let half = store.root.join("notes/disk.123.tmp");
        fs::write(&half, "").unwrap();
        assert!(store.notes().is_empty());
        // Nobody was told, so the whole note is told at once.
        store.set_note("disk", Some("full")).unwrap();
        assert_eq!(store.notes(), ["full"]);
    }

    #[test]
    fn a_note_is_told_once_to_runs_that_start_together() {
        let (_dir, project) = project();
        let store = &project.store;
        store.set_note("disk", Some("full")).unwrap();
        for _ in 0..50 {
            let _ = fs::remove_file(store.root.join("told"));
            let together = std::sync::Barrier::new(8);
            let told: usize = std::thread::scope(|scope| {
                let one = || {
                    together.wait();
                    store.notes().len()
                };
                let runs = [(); 8].map(|()| scope.spawn(one));
                runs.map(|run| run.join().unwrap()).iter().sum()
            });
            assert_eq!(told, 1);
        }
    }

    #[test]
    fn a_run_that_came_and_went_is_noticed() {
        let (_dir, project) = project();
        let store = &project.store;
        let before = store.last_run().unwrap();
        assert!(before.is_some());
        assert_eq!(store.last_run().unwrap(), before);
        let runs = [(); 2].map(|()| store.mark_run().unwrap());
        assert_eq!(store.last_run().unwrap(), None);
        drop(runs);
        let after = store.last_run().unwrap();
        assert!(after.is_some() && after != before);
    }

    #[test]
    fn what_cannot_be_deleted_does_not_keep_the_rest() {
        let (_dir, project) = project();
        let copy = project.copy(1);
        fs::create_dir_all(&copy.dir).unwrap();
        for name in ["a", "b", "c"] {
            // `remove_file` can't delete a directory.
            fs::create_dir_all(project.blobs().join(name)).unwrap();
            fs::write(project.blobs().join(format!("{name}-sent")), "x").unwrap();
        }
        assert!(!project.store.make_room(u64::MAX).unwrap());
        assert!(!copy.dir.exists());
        let left = names(&project.blobs());
        assert!(!left.iter().any(|name| name.ends_with("sent")), "{left:?}");
    }
}
