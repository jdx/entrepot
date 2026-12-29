//! What entrepot keeps on the worker, and who may use it when.
//!
//! ```text
//! bin/                  entrepot itself, one file for each build of it
//! locks/                never deleted, so that a lock always means the same thing
//! queue/                one ticket for each run that waits or runs
//! trash/                what is being deleted
//! projects/<project>/
//!     git/              Git objects, shared by the project's copies
//!     blobs/            file contents that were sent
//!     <n>/              a copy: its worktree and what is known about it
//! ```
//!
//! A run holds a shared lock on its project and an exclusive one on its copy.
//! Deleting takes an exclusive lock, and skips what is in use.

use crate::disk;
use entrepot_core::protocol::Project;
use entrepot_snapshot::{CopyDir, remove_all};
use eyre::{Context as _, Result, ensure};
use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

/// Released when dropped, or when the process ends in any way.
#[derive(Debug)]
pub struct Lock(#[allow(dead_code)] File);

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
        for dir in ["bin", "locks", "queue", "trash", "projects"] {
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
            if e.kind() != io::ErrorKind::PermissionDenied {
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

    /// Delete idle copies, the least useful first, until enough space is free.
    /// Returns whether it is.
    pub fn make_room(&self, wanted: u64) -> Result<bool> {
        if !disk::Space::of(&self.root)?.below(wanted) {
            return Ok(true);
        }
        self.empty_trash();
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
    pub fn choose(
        &self,
        worktree: &str,
        live: &[String],
        wait: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Chosen> {
        loop {
            // Held only while looking, so that two runs don't take the same one.
            let choosing = Lock::exclusive(&self.store.lock_path(&format!("{}.choose", self.id)))?;
            let copies = self.copies();
            for copy in &copies {
                let gone = |owner: String| owner != worktree && !live.contains(&owner);
                if copy.owner().is_some_and(gone) {
                    let _ = fs::remove_file(copy.dir.join("owner"));
                }
            }
            if let Some(copy) = copies
                .iter()
                .find(|copy| copy.owner().as_deref() == Some(worktree))
            {
                if let Some(lock) = copy.try_lock()? {
                    if !copy.dir.exists() {
                        // Deleted since it was listed.
                        continue;
                    }
                    let _ = fs::remove_file(copy.dir.join("wanted"));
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
                let _ = fs::write(copy.dir.join("wanted"), "");
                drop(choosing);
                wait()?;
                continue;
            }

            // Build output from another worktree beats none at all.
            for copy in by_usefulness(copies.clone()) {
                if (copy.owner().is_none() || copy.idle() > BORROW_AFTER)
                    && let Some(lock) = copy.try_lock()?
                    && copy.dir.exists()
                {
                    // Until the run gets to it, which it may never do.
                    fs::write(copy.dir.join("inherited"), "")?;
                    let _ = fs::remove_file(copy.dir.join("wanted"));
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

    pub fn owner(&self) -> Option<String> {
        fs::read_to_string(self.dir.join("owner")).ok()
    }

    fn set_owner(&self, worktree: &str) -> io::Result<()> {
        fs::write(self.dir.join("owner"), worktree)?;
        self.touch()
    }

    /// Whether it still has everything of the worktree that had it before.
    fn is_inherited(&self) -> bool {
        self.dir.join("inherited").exists()
    }

    /// Only what the new worktree may have is left.
    pub fn handed_over(&self) -> io::Result<()> {
        match fs::remove_file(self.dir.join("inherited")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    pub fn touch(&self) -> io::Result<()> {
        fs::write(self.dir.join("used"), "")
    }

    pub fn last_used(&self) -> SystemTime {
        modified(&self.dir.join("used")).unwrap_or(SystemTime::UNIX_EPOCH)
    }

    pub fn idle(&self) -> Duration {
        self.last_used().elapsed().unwrap_or_default()
    }

    /// Its size when it was last measured, measuring it if it was used since.
    pub fn size(&self) -> u64 {
        let file = self.dir.join("size");
        if modified(&file).is_some_and(|measured| measured >= self.last_used())
            && let Some(bytes) = fs::read_to_string(&file).ok().and_then(|s| s.parse().ok())
        {
            return bytes;
        }
        let bytes = disk::usage(&self.dir);
        let _ = fs::write(&file, bytes.to_string());
        bytes
    }

    pub fn delete_if_idle(&self) -> Result<bool> {
        let Some(_lock) = self.try_lock()? else {
            return Ok(false);
        };
        self.store
            .discard(&self.dir)
            .wrap_err_with(|| format!("could not delete {}", self.dir.display()))?;
        Ok(true)
    }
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
            .choose(worktree, &live, &mut || eyre::bail!("busy"))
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
        let result = project.choose("a", &live, &mut || eyre::bail!("busy"));
        assert_eq!(result.unwrap_err().to_string(), "busy");
        assert!(held.copy.dir.join("wanted").exists());
        let mut held = Some(held);
        let chosen = project.choose("a", &live, &mut || {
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
}
