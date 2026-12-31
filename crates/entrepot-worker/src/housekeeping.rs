//! Keeping entrepot's directory within its limits. Runs do this when they are
//! done, so that nobody waits for it.

use crate::config::{Config, Shared};
use crate::disk::{self, Space};
use crate::job;
use crate::mise;
use crate::process;
use crate::queue::{self, Ticket};
use crate::store::{Lock, ProjectDir, Store, by_usefulness, modified};
use crate::unexplained;
use entrepot_core::size::Size;
use entrepot_core::write_atomic;
use entrepot_snapshot::{Objects, remove_all};
use jdx_err::Result;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(24 * 3600);
/// How long another tool may take to tidy up.
const PATIENCE: Duration = Duration::from_secs(if cfg!(debug_assertions) { 3 } else { 600 });

/// `env` is what commands get here, for the tools that tidy up after themselves.
pub fn run(store: &Store, config: &Config, env: &[(OsString, OsString)]) -> Result<()> {
    // One at a time is enough.
    let Some(_lock) = Lock::try_exclusive(&store.lock_path("housekeeping"))? else {
        return Ok(());
    };
    store.empty_trash();

    for copy in store.copies() {
        if copy.idle() > config.max_idle {
            // Whatever fails here must not keep the rest from being tidied.
            let _ = copy.delete_if_idle();
        }
    }
    for project in store.projects() {
        let _ = project.delete_sent(DAY);
        let Some(_unused) = Lock::try_exclusive(&project.lock_path())? else {
            continue;
        };
        if project.copies().is_empty() && old(&project.dir, config.max_idle) {
            let _ = store.discard(&project.dir);
            continue;
        }
        remove_partial(&project);
        if project.git().join("HEAD").exists() {
            let _ = Objects::tidy(&project.git());
        }
    }
    for binary in entries(&store.root.join("bin")) {
        // Every run marks the one it uses. A name with a second part is one that
        // is being received.
        let partial = binary.extension().is_some();
        if old(&binary, if partial { HOUR } else { 3 * DAY }) {
            let _ = fs::remove_file(binary);
        }
    }
    let _ = mise::tidy(store);

    let quiet = quiet_since(store)?;
    let recorded = shrink(store, config)?;
    forget(store, config);
    let shared: u64 = config
        .shared
        .iter()
        .map(|shared| {
            let size = check_shared(store, shared, env);
            let counts = disk::same(&shared.path, &store.root);
            if counts { size } else { 0 }
        })
        .sum();
    let reported = report_unexplained(store, quiet, recorded + shared);

    // Last, since these start other programs.
    let telling = store.telling_marker();
    let _ = fs::rename(store.deleted_marker(), &telling);
    // It keeps a note of every configuration that it was told to trust.
    if telling.exists() && tidy(store, &["mise", "prune", "--configs", "--yes"], env) {
        let _ = fs::remove_file(&telling);
    }
    // On a full disk this fails, and tidying up is needed most then.
    reported
}

/// Warn if something that isn't known here takes more and more space. `quiet` is
/// what [`quiet_since`] gave before `known` was measured.
fn report_unexplained(store: &Store, quiet: Option<SystemTime>, known: u64) -> Result<()> {
    let space = Space::of(&store.root)?;
    // What a command is writing would look like something unknown.
    if quiet.is_some() && quiet_since(store)? == quiet {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs();
        let warning = unexplained::check(&store.root.join("disk"), now, space, known)?;
        store.set_note("disk", warning.as_deref())?;
    }
    Ok(())
}

/// None while a run may be writing something, else when the last one started.
fn quiet_since(store: &Store) -> Result<Option<SystemTime>> {
    // The command of a run whose process was killed goes on until this ends it.
    if !queue::is_empty(store)? {
        return Ok(None);
    }
    Ok(store.last_run()?)
}

/// What a process left that was killed while it made the Git storage, received
/// Git objects or wrote down how much a run had added. Only call this while no
/// run uses the project.
fn remove_partial(project: &ProjectDir) {
    let git = project.git();
    let dirs = [&project.dir, &git, &git.join("objects/pack")];
    for file in dirs.into_iter().flat_map(|dir| entries(dir)) {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("tmp_") || name.ends_with(".tmp") {
            let _ = remove_all(&file);
        }
    }
}

/// Keep to `min_free` and `max_size`, deleting what is cheapest to replace
/// first. Returns how much is left.
fn shrink(store: &Store, config: &Config) -> Result<u64> {
    // Before measuring, so that what it deletes doesn't count.
    store.make_room(config.min_free)?;
    let copies = by_usefulness(store.copies());
    let sizes: Vec<_> = copies.iter().map(|copy| copy.size()).collect();
    let projects = store.projects();
    let mut sent: Vec<_> = projects.iter().map(|p| disk::usage(&p.blobs())).collect();
    let git: Vec<_> = projects.iter().map(|p| disk::usage(&p.git())).collect();
    let mut total = [&sizes, &sent, &git].into_iter().flatten().sum::<u64>();

    for (project, size) in projects.iter().zip(&mut sent) {
        if total > config.max_size {
            total -= std::mem::take(size);
            // If a run is about to use them, they can go after the next one. No
            // copy has to go for them.
            if project.delete_sent(Duration::ZERO).unwrap_or(true) {
                *size = disk::usage(&project.blobs());
                total += *size;
            }
        }
    }
    for (copy, size) in copies.iter().zip(sizes) {
        if total > config.max_size && copy.delete_if_idle().unwrap_or(false) {
            total -= size;
        }
    }
    for ((project, git), sent) in projects.iter().zip(git).zip(sent) {
        if total > config.max_size && project.delete_if_unused().unwrap_or(false) {
            total -= git + sent;
        }
    }
    store.empty_trash();
    // They count, but the limit is not for them: they are in use, or go soon.
    Ok(total + disk::usage(&store.root.join("bin")) + disk::usage(&mise::dir(store)))
}

/// What is known about a shared directory is in files of this name.
fn shared_name(shared: &Shared) -> String {
    // Different names must stay different.
    let name = shared.name.replace('%', "%25").replace('/', "%2F");
    // A name that ends in `.tmp` would look like a file that is being written.
    format!("shared-{name}.dir")
}

/// Delete what is known about shared directories that aren't in the settings any
/// more, and what processes that were killed had half written.
fn forget(store: &Store, config: &Config) {
    let known: Vec<_> = config.shared.iter().map(shared_name).collect();
    for dir in [store.root.clone(), store.root.join("notes")] {
        for file in entries(&dir) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let shared = name.starts_with("shared-") && !known.iter().any(|k| *k == name);
            // Only this process writes them now, and it isn't doing so.
            if shared || name.ends_with(".tmp") {
                let _ = fs::remove_file(&file);
            }
        }
    }
}

/// Measure a directory that belongs to another tool, once a day because it can
/// be large, and have that tool tidy up when it is over its limit. Returns its
/// last known size.
fn check_shared(store: &Store, shared: &Shared, env: &[(OsString, OsString)]) -> u64 {
    let name = shared_name(shared);
    let file = store.root.join(&name);
    // New settings count at once.
    let settings = format!("{:?} {} {:?}", shared.path, shared.max_size, shared.clean);
    if !old(&file, DAY)
        && let Ok(text) = fs::read_to_string(&file)
        && let Some((size, rest)) = text.split_once(' ')
        && rest == settings
        && let Ok(size) = size.parse()
    {
        return size;
    }
    // Links inside aren't followed, but the directory itself may be one.
    let measure = || {
        let real = shared.path.canonicalize();
        disk::usage(real.as_ref().unwrap_or(&shared.path))
    };
    let mut size = measure();
    if size > shared.max_size && !shared.clean.is_empty() {
        tidy(store, &shared.clean, env);
        size = measure();
    }
    let _ = write_atomic(&file, format!("{size} {settings}").as_bytes());
    let warning = (size > shared.max_size).then(|| {
        format!(
            "`{}` on the worker takes {}, more than the {} allowed for it in worker.toml",
            shared.path.display(),
            Size(size),
            Size(shared.max_size)
        )
    });
    let _ = store.set_note(&name, warning.as_deref());
    size
}

/// Run another tool's own command to tidy up. One that hangs would keep
/// entrepot from ever tidying up again, so it is killed. Returns whether there
/// is nothing left to do, which includes that the tool doesn't exist.
fn tidy(store: &Store, command: &[impl AsRef<str>], env: &[(OsString, OsString)]) -> bool {
    // If this process is killed, the next one finds the ticket and ends the
    // command. It takes no slot from anybody. On a full disk it can't be made,
    // but tidying up is needed most then.
    let ticket = Ticket::take(store).and_then(|ticket| ticket.ended().map(|()| ticket));
    let id = match &ticket {
        Ok(ticket) => ticket.job.clone(),
        Err(_) => format!("tidy-{}", std::process::id()),
    };
    let mut child = Command::new(command[0].as_ref());
    child
        .args(command[1..].iter().map(AsRef::as_ref))
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env(process::MARKER, &id)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Ending it ends its whole session, which must not be this one.
    // SAFETY: `setsid` is async-signal-safe.
    unsafe {
        child.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    process::watch(&id);
    let mut child = match child.spawn() {
        Ok(child) => child,
        Err(e) => {
            process::forget(&id);
            return e.kind() == io::ErrorKind::NotFound;
        }
    };
    let start = Instant::now();
    let done = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() < PATIENCE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => break false,
        }
    };
    // Also what it left in the background.
    job::clear(&id);
    if !process::processes(&id).is_empty() {
        // The kernel can't end it now, as when a disk is broken. Waiting could
        // take forever. The ticket stays, so that the next run tries again.
        std::mem::forget(ticket);
    }
    done
}

fn entries(dir: &Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect()
}

fn old(path: &Path, limit: Duration) -> bool {
    modified(path).is_some_and(|t| t.elapsed().unwrap_or_default() > limit)
}

#[cfg(test)]
// Nothing here may start a program: until it runs, it holds the locks of all
// other tests too.
mod tests {
    use super::*;
    use entrepot_core::protocol::Project;

    const KIB: u64 = 1024;

    /// A project with an idle copy of 300 KiB and a sent file of 1 MiB.
    fn project() -> (tempfile::TempDir, Store, ProjectDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let id = "demo-1".into();
        let name = "demo".into();
        let project = store.project(&Project { id, name }).unwrap();
        for (path, kib) in [("1/file", 300), ("blobs/sent/file", 1024)] {
            let path = project.dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![1; kib * 1024]).unwrap();
        }
        (dir, store, project)
    }

    fn config(max_size: u64, min_free: u64) -> Config {
        Config {
            max_jobs: 1,
            max_size,
            max_run_size: 0,
            min_free,
            max_idle: DAY,
            min_free_memory: 0,
            nice: 0,
            path: vec![],
            shared: vec![],
        }
    }

    #[test]
    fn what_could_not_be_deleted_still_counts() {
        let (_dir, store, project) = project();
        // `sent` is a directory, which entrepot doesn't expect there, so it stays.
        let left = shrink(&store, &config(500 * KIB, 0)).unwrap();
        assert!(!project.dir.join("1").exists());
        // Then the project had no copies any more, and all of it went.
        assert!(!project.dir.exists());
        assert!(left < 100 * KIB, "{left}");
    }

    #[test]
    fn no_copy_goes_for_files_that_a_run_is_about_to_use() {
        let (_dir, store, project) = project();
        let _run = Lock::try_shared(&project.sent_lock_path()).unwrap();
        shrink(&store, &config(500 * KIB, 0)).unwrap();
        assert!(project.dir.join("1/file").exists());
    }

    #[test]
    fn what_was_deleted_for_free_space_does_not_count() {
        let (_dir, store, project) = project();
        fs::remove_dir_all(project.blobs()).unwrap();
        let left = shrink(&store, &config(u64::MAX, u64::MAX)).unwrap();
        assert!(!project.dir.join("1").exists());
        assert!(left < 100 * KIB, "{left}");
    }

    #[test]
    fn shared_directories_with_similar_names_are_told_apart() {
        let (dir, store, _project) = project();
        let mut config = config(u64::MAX, 0);
        let limits = [("a-b", 0), ("a/b", u64::MAX), ("a%2Fb", 0), ("a%b", 0)];
        for (name, max_size) in limits {
            config.shared.push(Shared {
                name: name.into(),
                path: dir.path().to_owned(),
                max_size,
                clean: vec![],
            });
        }
        for shared in &config.shared {
            check_shared(&store, shared, &[]);
        }
        forget(&store, &config);
        assert_eq!(store.notes().len(), 3);
        for shared in &config.shared {
            assert!(store.root.join(shared_name(shared)).exists());
        }
    }

    #[test]
    fn a_shared_directory_may_have_any_name() {
        let (dir, store, _project) = project();
        let mut config = config(u64::MAX, 0);
        config.shared.push(Shared {
            name: "cache.123.tmp".into(),
            path: dir.path().to_owned(),
            max_size: 1,
            clean: vec![],
        });
        check_shared(&store, &config.shared[0], &[]);
        forget(&store, &config);
        assert_eq!(store.notes().len(), 1);
    }
}
